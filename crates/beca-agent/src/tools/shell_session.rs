use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::policy::{Decision, ToolPolicy};
use crate::tool::{Tool, ToolContext, ToolDefinition, ToolOutput};

const MAX_SESSIONS: usize = 4;
const MAX_BUFFER_BYTES: usize = 64 * 1024;
const MAX_WAIT_SECS: u64 = 120;

struct OutputBuffer {
    text: String,
    total_bytes: usize,
    truncated: bool,
}

impl OutputBuffer {
    fn new() -> Self {
        Self {
            text: String::new(),
            total_bytes: 0,
            truncated: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total_bytes += chunk.len();
        self.text.push_str(&String::from_utf8_lossy(chunk));
        if self.text.len() > MAX_BUFFER_BYTES {
            let mut cut = self.text.len() - MAX_BUFFER_BYTES;
            while cut < self.text.len() && !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.truncated = true;
        }
    }

    fn snapshot_tail(&self, max_bytes: usize) -> (String, usize, bool) {
        let mut start = self.text.len().saturating_sub(max_bytes);
        while start < self.text.len() && !self.text.is_char_boundary(start) {
            start += 1;
        }
        (
            self.text[start..].to_string(),
            self.total_bytes,
            self.truncated || start > 0,
        )
    }
}

struct SessionState {
    child: Child,
    finished: Option<Option<i32>>,
    killed: bool,
}

struct Session {
    id: u64,
    command: String,
    started: Instant,
    state: Mutex<SessionState>,
    buffer: Arc<Mutex<OutputBuffer>>,
    readers: Mutex<Vec<JoinHandle<()>>>,
}

impl Session {
    /// Atualiza o estado via `try_wait`; quando termina, junta as threads de
    /// leitura para garantir que a saída final já esteja no buffer.
    fn poll(&self) -> (Option<Option<i32>>, bool) {
        let just_finished = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.finished.is_none() {
                match state.child.try_wait() {
                    Ok(Some(status)) => {
                        state.finished = Some(status.code());
                        true
                    }
                    Ok(None) => false,
                    Err(_) => {
                        state.finished = Some(None);
                        true
                    }
                }
            } else {
                false
            }
        };
        if just_finished {
            self.join_readers();
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.finished, state.killed)
    }

    fn join_readers(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *readers)
        };
        for handle in handles {
            let _ = handle.join();
        }
    }

    fn status_line(&self, finished: Option<Option<i32>>, killed: bool) -> String {
        if killed {
            format!("session sh-{}: killed", self.id)
        } else {
            match finished {
                Some(Some(code)) => format!("session sh-{}: finished exit_code={code}", self.id),
                Some(None) => format!("session sh-{}: finished (terminated by signal)", self.id),
                None => format!("session sh-{}: running", self.id),
            }
        }
    }

    fn kill(&self) -> Result<String, String> {
        let already_finished = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.finished.is_some() {
                true
            } else {
                let pid = state.child.id() as i32;
                // Process group criado com `process_group(0)`: -pid mata o
                // bash e todos os descendentes do grupo.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                let _ = state.child.wait();
                state.finished = Some(None);
                state.killed = true;
                false
            }
        };
        if already_finished {
            return Ok(format!("session sh-{} already finished", self.id));
        }
        self.join_readers();
        Ok(format!("killed session sh-{}", self.id))
    }

    fn kill_quietly(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.finished.is_none() {
            let pid = state.child.id() as i32;
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
            let _ = state.child.wait();
            state.finished = Some(None);
            state.killed = true;
        }
    }

    fn snapshot(&self, max_bytes: usize) -> (String, Option<Option<i32>>, bool, usize, bool) {
        let (finished, killed) = self.poll();
        let (text, total, truncated) = self
            .buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot_tail(max_bytes);
        (text, finished, killed, total, truncated)
    }

    fn format_output(&self, max_bytes: usize) -> String {
        let (text, finished, killed, total, truncated) = self.snapshot(max_bytes);
        let status = self.status_line(finished, killed);
        let mut out = format!(
            "{status} ({}s, total {total} bytes)\n",
            self.started.elapsed().as_secs()
        );
        if text.is_empty() {
            if finished.is_none() {
                out.push_str("(no output yet)");
            } else {
                out.push_str("(no output)");
            }
        } else {
            out.push_str(&text);
            if !text.ends_with('\n') {
                out.push('\n');
            }
        }
        if truncated {
            out.push_str("[output truncated]\n");
        }
        out
    }
}

struct ManagerState {
    next_id: u64,
    sessions: BTreeMap<u64, Arc<Session>>,
}

pub struct SessionManager {
    state: Mutex<ManagerState>,
}

impl SessionManager {
    fn new() -> Self {
        Self {
            state: Mutex::new(ManagerState {
                next_id: 0,
                sessions: BTreeMap::new(),
            }),
        }
    }

    fn start(&self, command: &str, cwd: &PathBuf) -> Result<String, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.sessions.len() >= MAX_SESSIONS {
            let removable = state.sessions.iter().find_map(|(id, session)| {
                let (finished, _) = session.poll();
                finished.is_some().then_some(*id)
            });
            match removable {
                Some(id) => {
                    state.sessions.remove(&id);
                }
                None => {
                    return Err(format!(
                        "too many sessions (max {MAX_SESSIONS} active); kill or wait for one to finish"
                    ));
                }
            }
        }
        let mut process = Command::new("bash");
        process
            .arg("-c")
            .arg(command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(cwd)
            .process_group(0);
        let mut child = process
            .spawn()
            .map_err(|error| format!("spawn shell failed: {error}"))?;
        let id = state.next_id + 1;
        state.next_id = id;
        let pid = child.id();
        let buffer = Arc::new(Mutex::new(OutputBuffer::new()));
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(spawn_reader(stdout, buffer.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(spawn_reader(stderr, buffer.clone()));
        }
        let session = Arc::new(Session {
            id,
            command: command.to_string(),
            started: Instant::now(),
            state: Mutex::new(SessionState {
                child,
                finished: None,
                killed: false,
            }),
            buffer,
            readers: Mutex::new(readers),
        });
        state.sessions.insert(id, session);
        Ok(format!(
            "started session sh-{id} (pid {pid}) in {}\ncommand: {command}",
            cwd.display()
        ))
    }

    fn get(&self, id: u64) -> Option<Arc<Session>> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sessions.get(&id).cloned()
    }

    fn all(&self) -> Vec<Arc<Session>> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.sessions.values().cloned().collect()
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        let sessions: Vec<Arc<Session>> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.sessions.values().cloned().collect()
        };
        for session in sessions {
            session.kill_quietly();
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    buffer: Arc<Mutex<OutputBuffer>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    let mut buffer = buffer.lock().unwrap_or_else(|e| e.into_inner());
                    buffer.push(&chunk[..count]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

pub struct ShellSessionTool {
    cwd: PathBuf,
    manager: Arc<SessionManager>,
}

impl ShellSessionTool {
    pub fn new(home: PathBuf) -> Self {
        Self {
            cwd: home,
            manager: Arc::new(SessionManager::new()),
        }
    }

    fn resolve_cwd(&self, raw: Option<&str>) -> PathBuf {
        let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
            return self.cwd.clone();
        };
        if raw == "~" {
            return self.cwd.clone();
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return self.cwd.join(rest);
        }
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            self.cwd.join(path)
        }
    }

    fn run(&self, arguments: &Value, cancel: Option<&AtomicBool>) -> ToolOutput {
        let Some(action) = arguments
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|action| !action.is_empty())
        else {
            return ToolOutput::error("missing required argument: action");
        };
        match action {
            "start" => {
                let Some(command) = arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .filter(|command| !command.trim().is_empty())
                else {
                    return ToolOutput::error("missing required argument for start: command");
                };
                let cwd = self.resolve_cwd(arguments.get("cwd").and_then(Value::as_str));
                match self.manager.start(command, &cwd) {
                    Ok(message) => ToolOutput::ok(message),
                    Err(error) => ToolOutput::error(error),
                }
            }
            "status" => {
                let Some(id) = session_id(arguments) else {
                    return ToolOutput::error("missing or invalid session id (example: sh-1)");
                };
                let Some(session) = self.manager.get(id) else {
                    return ToolOutput::error(format!("unknown session: sh-{id}"));
                };
                let (finished, killed) = session.poll();
                ToolOutput::ok(format!(
                    "{} ({}s)\ncommand: {}",
                    session.status_line(finished, killed),
                    session.started.elapsed().as_secs(),
                    session.command
                ))
            }
            "output" => {
                let Some(id) = session_id(arguments) else {
                    return ToolOutput::error("missing or invalid session id (example: sh-1)");
                };
                let Some(session) = self.manager.get(id) else {
                    return ToolOutput::error(format!("unknown session: sh-{id}"));
                };
                let max_bytes = arguments
                    .get("max_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(16_000)
                    .clamp(256, MAX_BUFFER_BYTES as u64) as usize;
                ToolOutput::ok(session.format_output(max_bytes))
            }
            "wait" => {
                let Some(id) = session_id(arguments) else {
                    return ToolOutput::error("missing or invalid session id (example: sh-1)");
                };
                let Some(session) = self.manager.get(id) else {
                    return ToolOutput::error(format!("unknown session: sh-{id}"));
                };
                let timeout_secs = arguments
                    .get("timeout_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(30)
                    .clamp(1, MAX_WAIT_SECS);
                let deadline = Instant::now() + Duration::from_secs(timeout_secs);
                loop {
                    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                        return ToolOutput::error("cancelled while waiting for session");
                    }
                    let (finished, _) = session.poll();
                    if finished.is_some() {
                        return ToolOutput::ok(session.format_output(16_000));
                    }
                    if Instant::now() >= deadline {
                        let mut out =
                            format!("session sh-{id} still running after {timeout_secs}s\n");
                        out.push_str(&session.format_output(4_000));
                        return ToolOutput::ok(out);
                    }
                    thread::sleep(Duration::from_millis(25));
                }
            }
            "kill" => {
                let Some(id) = session_id(arguments) else {
                    return ToolOutput::error("missing or invalid session id (example: sh-1)");
                };
                let Some(session) = self.manager.get(id) else {
                    return ToolOutput::error(format!("unknown session: sh-{id}"));
                };
                match session.kill() {
                    Ok(message) => ToolOutput::ok(message),
                    Err(error) => ToolOutput::error(error),
                }
            }
            "list" => {
                let sessions = self.manager.all();
                if sessions.is_empty() {
                    return ToolOutput::ok("(no sessions)");
                }
                let mut lines = Vec::new();
                for session in sessions {
                    let (finished, killed) = session.poll();
                    lines.push(format!(
                        "{} ({}s): {}",
                        session.status_line(finished, killed),
                        session.started.elapsed().as_secs(),
                        session.command
                    ));
                }
                ToolOutput::ok(lines.join("\n"))
            }
            other => ToolOutput::error(format!(
                "unknown shell_session action: {other} (expected start, status, output, wait, kill or list)"
            )),
        }
    }
}

fn session_id(arguments: &Value) -> Option<u64> {
    let raw = arguments.get("id").and_then(Value::as_str)?.trim();
    let raw = raw.strip_prefix("sh-").unwrap_or(raw);
    raw.parse::<u64>().ok().filter(|id| *id > 0)
}

impl Tool for ShellSessionTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "shell_session".into(),
            description: "Manages background bash sessions (max 4) with their own process group. Actions: start (command, optional cwd), status (id), output (id, optional max_bytes), wait (id, optional timeout_secs), kill (id), list. Use for long-running interactive/dev processes; output buffer keeps the last 64 KiB."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["start", "status", "output", "wait", "kill", "list"]},
                    "id": {"type": "string", "description": "Session id returned by start (e.g. sh-1)"},
                    "command": {"type": "string", "description": "Bash command line (action=start)"},
                    "cwd": {"type": "string", "description": "Working directory (default $HOME)"},
                    "timeout_secs": {"type": "integer", "description": "Wait timeout in seconds 1-120 (default 30)"},
                    "max_bytes": {"type": "integer", "description": "Max output bytes to return (action=output)"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, arguments: &Value, policy: &ToolPolicy) -> Decision {
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("");
        if action != "start" {
            return Decision::Allow;
        }
        let command = arguments
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut decision = policy.decide_command(command);
        if let Some(cwd) = arguments
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.trim().is_empty())
        {
            decision = decision.max(policy.decide_path(&policy.resolve(cwd)));
        }
        decision
    }

    fn execute(&self, arguments: &Value) -> ToolOutput {
        self.run(arguments, None)
    }

    fn execute_with_ctx(&self, arguments: &Value, ctx: &mut ToolContext<'_>) -> ToolOutput {
        self.run(arguments, Some(ctx.cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> ShellSessionTool {
        ShellSessionTool::new(std::env::temp_dir())
    }

    fn start(tool: &ShellSessionTool, command: &str) -> String {
        let out = tool.execute(&json!({"action": "start", "command": command}));
        assert!(!out.is_error, "{}", out.content);
        out.content.split_whitespace().nth(2).unwrap().to_string()
    }

    #[test]
    fn start_wait_output_and_status() {
        let tool = tool();
        let id = start(&tool, "echo hello-session; echo err-line >&2; exit 3");
        let waited = tool.execute(&json!({"action": "wait", "id": id, "timeout_secs": 5}));
        assert!(!waited.is_error, "{}", waited.content);
        assert!(waited.content.contains("finished exit_code=3"));
        assert!(waited.content.contains("hello-session"));
        assert!(waited.content.contains("err-line"));
        let status = tool.execute(&json!({"action": "status", "id": id}));
        assert!(status.content.contains("finished exit_code=3"));
        let listed = tool.execute(&json!({"action": "list"}));
        assert!(listed.content.contains(&id));
    }

    #[test]
    fn kill_terminates_process_group() {
        let tool = tool();
        let id = start(&tool, "sleep 30");
        let running = tool.execute(&json!({"action": "output", "id": id}));
        assert!(running.content.contains("running"));
        let killed = tool.execute(&json!({"action": "kill", "id": id}));
        assert!(!killed.is_error, "{}", killed.content);
        assert!(killed.content.contains("killed"));
        let status = tool.execute(&json!({"action": "status", "id": id}));
        assert!(status.content.contains("killed"));
    }

    #[test]
    fn wait_timeout_reports_running_and_unknown_id_errors() {
        let tool = tool();
        let id = start(&tool, "sleep 5");
        let waited = tool.execute(&json!({"action": "wait", "id": id, "timeout_secs": 1}));
        assert!(waited.content.contains("still running"));
        let _ = tool.execute(&json!({"action": "kill", "id": id}));
        assert!(
            tool.execute(&json!({"action": "status", "id": "sh-999"}))
                .is_error
        );
        assert!(tool.execute(&json!({"action": "start"})).is_error);
    }

    #[test]
    fn limits_active_sessions() {
        let tool = tool();
        let mut ids = Vec::new();
        for _ in 0..MAX_SESSIONS {
            ids.push(start(&tool, "sleep 30"));
        }
        let extra = tool.execute(&json!({"action": "start", "command": "echo nope"}));
        assert!(extra.is_error);
        assert!(extra.content.contains("too many sessions"));
        for id in ids {
            let _ = tool.execute(&json!({"action": "kill", "id": id}));
        }
    }

    #[test]
    fn policy_checks_started_command_and_cwd() {
        let tool = tool();
        let policy = ToolPolicy::new(std::env::temp_dir(), "home", vec![], vec![]);
        assert_eq!(
            tool.decision(&json!({"action": "start", "command": "echo ok"}), &policy),
            Decision::Allow
        );
        assert_eq!(
            tool.decision(
                &json!({"action": "start", "command": "sudo -n true"}),
                &policy
            ),
            Decision::Ask
        );
        assert_eq!(
            tool.decision(&json!({"action": "status", "id": "sh-1"}), &policy),
            Decision::Allow
        );
    }
}

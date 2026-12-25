use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use beca_core::config::{AiMcpConfig, McpServerConfig};
use serde_json::{Value, json};

use crate::process::truncate;
use crate::registry::ToolRegistry;
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_CALL_OUTPUT: usize = 128 * 1024;

/// Ferramenta descoberta em um servidor MCP (`tools/list`).
#[derive(Debug, Clone)]
pub struct McpToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Cliente JSON-RPC 2.0 sobre stdio de um servidor MCP.
pub struct McpConnection {
    server: String,
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    incoming: Mutex<mpsc::Receiver<String>>,
    call_lock: Mutex<()>,
    next_id: AtomicU64,
    timeout: Duration,
}

impl McpConnection {
    /// Inicia o servidor e realiza o handshake (`initialize` +
    /// `notifications/initialized`).
    pub fn connect(
        name: &str,
        cfg: &McpServerConfig,
        startup_timeout: Duration,
    ) -> Result<Arc<McpConnection>, String> {
        let command = cfg.command.trim();
        if command.is_empty() {
            return Err("empty MCP server command".into());
        }
        let mut process = Command::new(command);
        process
            .args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in &cfg.env {
            process.env(key, value);
        }
        let mut child = process
            .spawn()
            .map_err(|error| format!("spawn failed: {error}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "missing stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing stdout pipe".to_string())?;
        let (tx, rx) = mpsc::channel::<String>();
        let reader_name = format!("mcp-reader-{name}");
        thread::Builder::new()
            .name(reader_name)
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(line) => {
                            if tx.send(line).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|error| format!("spawn reader thread failed: {error}"))?;

        let timeout = Duration::from_secs(cfg.timeout_secs.clamp(1, 600));
        let connection = Arc::new(McpConnection {
            server: name.to_string(),
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            incoming: Mutex::new(rx),
            call_lock: Mutex::new(()),
            next_id: AtomicU64::new(0),
            timeout,
        });
        connection.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "beca",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
            startup_timeout,
        )?;
        connection.notify("notifications/initialized", json!({}))?;
        Ok(connection)
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let _call = self.call_lock.lock().unwrap_or_else(|e| e.into_inner());
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&payload)
            .map_err(|error| format!("serialize request failed: {error}"))?;
        line.push('\n');
        {
            let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
            stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush())
                .map_err(|error| format!("write to server {} failed: {error}", self.server))?;
        }
        let deadline = Instant::now() + timeout;
        let incoming = self.incoming.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "MCP {} request `{method}` timed out after {}s",
                    self.server,
                    timeout.as_secs()
                ));
            }
            let remaining = deadline - now;
            match incoming.recv_timeout(remaining) {
                Ok(line) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    if value.get("id").and_then(Value::as_u64) != Some(id) {
                        // Notificação ou resposta antiga: ignora.
                        continue;
                    }
                    if let Some(error) = value.get("error") {
                        let message = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error");
                        return Err(format!("MCP {method} error: {message}"));
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!("MCP server {} closed the connection", self.server));
                }
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&payload)
            .map_err(|error| format!("serialize notification failed: {error}"))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|error| format!("write to server {} failed: {error}", self.server))
    }

    pub fn list_tools(&self) -> Result<Vec<McpToolSpec>, String> {
        let result = self.request("tools/list", json!({}), self.timeout)?;
        Ok(parse_tool_specs(&result))
    }

    /// Executa `tools/call`; retorna `(texto, is_error)`.
    pub fn call_tool(&self, tool: &str, arguments: &Value) -> Result<(String, bool), String> {
        let result = self.request(
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
            self.timeout,
        )?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut parts = Vec::new();
        if let Some(items) = result.get("content").and_then(Value::as_array) {
            for item in items {
                match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            parts.push(text.to_string());
                        }
                    }
                    Some("resource") => {
                        if let Some(text) = item
                            .get("resource")
                            .and_then(|resource| resource.get("text"))
                            .and_then(Value::as_str)
                        {
                            parts.push(text.to_string());
                        } else {
                            parts.push(format!("[resource] {}", item));
                        }
                    }
                    Some(kind) => parts.push(format!("[{kind} content]")),
                    None => parts.push(item.to_string()),
                }
            }
        }
        if parts.is_empty()
            && let Some(structured) = result.get("structuredContent")
            && !structured.is_null()
        {
            parts.push(
                serde_json::to_string_pretty(structured).unwrap_or_else(|_| structured.to_string()),
            );
        }
        let content = if parts.is_empty() {
            if result.is_null() {
                "(empty result)".to_string()
            } else {
                result.to_string()
            }
        } else {
            parts.join("\n")
        };
        Ok((truncate(&content, MAX_CALL_OUTPUT), is_error))
    }
}

impl Drop for McpConnection {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn parse_tool_specs(result: &Value) -> Vec<McpToolSpec> {
    let mut specs = Vec::new();
    let Some(items) = result.get("tools").and_then(Value::as_array) else {
        return specs;
    };
    for item in items {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let schema = item
            .get("inputSchema")
            .or_else(|| item.get("input_schema"))
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        specs.push(McpToolSpec {
            name: name.to_string(),
            description,
            input_schema: schema,
        });
    }
    specs
}

/// Ferramenta exposta ao modelo que delega para `tools/call` no servidor MCP.
pub struct McpTool {
    tool_name: String,
    remote_name: String,
    server: String,
    trusted: bool,
    description: String,
    parameters: Value,
    connection: Arc<McpConnection>,
}

impl Tool for McpTool {
    fn definition(&self) -> ToolDefinition {
        let description = if self.description.is_empty() {
            format!(
                "MCP tool `{}` from server `{}`.",
                self.remote_name, self.server
            )
        } else {
            format!("{}\n(MCP server: {})", self.description, self.server)
        };
        ToolDefinition {
            name: self.tool_name.clone(),
            description,
            parameters: self.parameters.clone(),
        }
    }

    fn decision(
        &self,
        arguments: &Value,
        policy: &crate::policy::ToolPolicy,
    ) -> crate::policy::Decision {
        // `trusted=true` libera execução sem confirmação, mas nunca contorna
        // um `deny` da `ToolPolicy` (caminhos protegidos, sudo, fora do escopo).
        let mut decision = if self.trusted {
            crate::policy::Decision::Allow
        } else {
            crate::policy::Decision::Ask
        };
        for path in mcp_path_arguments(arguments) {
            decision = decision.max(policy.decide_path(&path));
            if decision == crate::policy::Decision::Deny {
                break;
            }
        }
        decision
    }

    fn execute(&self, arguments: &Value) -> ToolOutput {
        match self.connection.call_tool(&self.remote_name, arguments) {
            Ok((content, is_error)) => {
                if is_error {
                    ToolOutput::error(content)
                } else {
                    ToolOutput::ok(content)
                }
            }
            Err(error) => ToolOutput::error(format!(
                "MCP tool {}@{} failed: {error}",
                self.remote_name, self.server
            )),
        }
    }
}

/// Extrai strings que parecem caminhos de arquivo dos argumentos JSON de
/// tools/call (valores de string que começam em /, ~/, ./ ou contêm ..).
fn mcp_path_arguments(arguments: &Value) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    fn collect(value: &Value, out: &mut Vec<std::path::PathBuf>) {
        match value {
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.starts_with('/')
                    || trimmed.starts_with('~')
                    || trimmed.starts_with("./")
                    || trimmed.starts_with("../")
                    || trimmed.contains("..")
                {
                    out.push(std::path::PathBuf::from(trimmed));
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, out);
                }
            }
            Value::Object(map) => {
                for (_, value) in map {
                    collect(value, out);
                }
            }
            _ => {}
        }
    }
    collect(arguments, &mut paths);
    paths
}

fn sanitize_component(raw: &str) -> String {
    let mut out: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push_str("tool");
    }
    out
}

fn exposed_name(server: &str, tool: &str) -> String {
    let mut name = format!(
        "mcp_{}_{}",
        sanitize_component(server),
        sanitize_component(tool)
    );
    if name.len() > 64 {
        name.truncate(64);
    }
    name
}

/// Inicia os servidores MCP habilitados em background e registra as
/// ferramentas descobertas no registro compartilhado (não atrasa `ai:show`).
pub fn spawn_servers(cfg: &AiMcpConfig, registry: &ToolRegistry) {
    if !cfg.enabled {
        return;
    }
    let startup = Duration::from_secs(cfg.startup_timeout_secs.clamp(1, 300));
    for (name, server_cfg) in &cfg.servers {
        if !server_cfg.enabled || server_cfg.command.trim().is_empty() {
            continue;
        }
        let name = name.clone();
        let log_name = name.clone();
        let server_cfg = server_cfg.clone();
        let registry = registry.clone();
        let thread_name = format!("mcp-init-{name}");
        let spawned = thread::Builder::new().name(thread_name).spawn(move || {
            match McpConnection::connect(&name, &server_cfg, startup) {
                Ok(connection) => match connection.list_tools() {
                    Ok(specs) => {
                        let mut count = 0usize;
                        for spec in specs {
                            let tool = McpTool {
                                tool_name: exposed_name(&name, &spec.name),
                                remote_name: spec.name.clone(),
                                server: name.clone(),
                                trusted: server_cfg.trusted,
                                description: spec.description,
                                parameters: spec.input_schema,
                                connection: connection.clone(),
                            };
                            match registry.register_shared(Box::new(tool)) {
                                Ok(()) => count += 1,
                                Err(error) => eprintln!("[mcp] {name}: {error}"),
                            }
                        }
                        eprintln!("[mcp] {name}: {count} tool(s) registered");
                    }
                    Err(error) => eprintln!("[mcp] {name}: tools/list failed: {error}"),
                },
                Err(error) => eprintln!("[mcp] {name}: {error}"),
            }
        });
        if let Err(error) = spawned {
            eprintln!("[mcp] {log_name}: failed to spawn init thread: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::Decision;

    #[test]
    fn parses_tool_specs_and_sanitizes_names() {
        let result = json!({
            "tools": [
                {"name": "echo", "description": "Echoes", "inputSchema": {"type":"object","properties":{"text":{"type":"string"}}}},
                {"name": "no-schema"},
                {"description": "sem nome"}
            ]
        });
        let specs = parse_tool_specs(&result);
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].name, "echo");
        assert_eq!(specs[0].description, "Echoes");
        assert_eq!(specs[1].input_schema["type"], "object");
        assert_eq!(sanitize_component("my server/tool"), "my_server_tool");
        assert_eq!(exposed_name("demo", "say.hi"), "mcp_demo_say_hi");
    }

    #[test]
    fn mcp_path_arguments_extracts_path_strings() {
        let args = json!({
            "text": "olá",
            "path": "/etc/hostname",
            "nested": {"file": "~/notes.txt"},
            "list": ["./a.txt", "../b.txt", "não é caminho", "/c/d"],
            "number": 42,
        });
        let paths = mcp_path_arguments(&args);
        let paths: Vec<String> = paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        assert!(paths.contains(&"/etc/hostname".to_string()));
        assert!(paths.iter().any(|p| p.ends_with("/notes.txt")));
        assert!(paths.contains(&"./a.txt".to_string()));
        assert!(paths.contains(&"../b.txt".to_string()));
        assert!(paths.contains(&"/c/d".to_string()));
        assert!(!paths.contains(&"não é caminho".to_string()));
    }

    #[test]
    fn trusted_mcp_decision_respects_deny_policy() {
        use crate::policy::ToolPolicy;
        let home = tempfile::tempdir().unwrap();
        let policy = ToolPolicy::new(
            home.path().to_path_buf(),
            "home",
            vec!["~/.ssh".into()],
            Vec::new(),
        );
        let decide = |trusted: bool, arguments: &Value| -> Decision {
            let mut decision = if trusted {
                Decision::Allow
            } else {
                Decision::Ask
            };
            for path in mcp_path_arguments(arguments) {
                decision = decision.max(policy.decide_path(&path));
                if decision == Decision::Deny {
                    break;
                }
            }
            decision
        };
        // untrusted pede confirmação fora do escopo.
        assert_eq!(
            decide(false, &json!({"path": "/etc/hostname"})),
            Decision::Ask
        );
        // trusted=true permite caminho dentro do home.
        assert_eq!(
            decide(true, &json!({"path": home.path().join("notes.txt")})),
            Decision::Allow
        );
        // trusted=true NÃO contorna deny de ~/.ssh.
        assert_eq!(
            decide(true, &json!({"path": home.path().join(".ssh/id_rsa")})),
            Decision::Deny
        );
        // trusted=true com array de caminhos: um deny vence.
        assert_eq!(
            decide(
                true,
                &json!({"paths": [home.path().join("notes.txt"), home.path().join(".ssh/id_rsa")]})
            ),
            Decision::Deny
        );
    }
}

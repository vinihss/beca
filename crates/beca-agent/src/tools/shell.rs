use std::time::Duration;

use serde_json::{Value, json};

use crate::policy::{Decision, ToolPolicy};
use crate::process::run_command;
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_SHELL_OUTPUT: usize = 32 * 1024;

pub struct ShellTool {
    pub timeout_secs: u64,
    pub cwd: std::path::PathBuf,
}

impl ShellTool {
    pub fn new(timeout_secs: u64, cwd: std::path::PathBuf) -> Self {
        Self {
            timeout_secs: timeout_secs.clamp(1, 300),
            cwd,
        }
    }
}

impl Tool for ShellTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "shell".into(),
            description: "Runs a bash command and returns exit code, stdout and stderr. Working directory defaults to $HOME; use with care."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Bash command line"},
                    "timeout_secs": {"type": "integer", "description": "Timeout in seconds (default from config)"},
                    "cwd": {"type": "string", "description": "Working directory (default $HOME)"}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        let mut decision = policy.decide_command(command);
        if let Some(cwd) = args
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.is_empty())
        {
            let cwd_decision = policy.decide_path(&policy.resolve(cwd));
            if matches!(cwd_decision, Decision::Deny) {
                return Decision::Deny;
            }
            if cwd_decision == Decision::Ask {
                decision = Decision::Ask;
            }
        }
        decision
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(command) = args
            .get("command")
            .and_then(Value::as_str)
            .filter(|command| !command.trim().is_empty())
        else {
            return ToolOutput::error("missing required argument: command");
        };
        let timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(self.timeout_secs)
            .clamp(1, 300);
        let cwd = args
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|cwd| !cwd.trim().is_empty())
            .map(|raw| {
                let raw = raw.trim();
                if let Some(rest) = raw.strip_prefix("~/") {
                    self.cwd.join(rest)
                } else {
                    let path = std::path::PathBuf::from(raw);
                    if path.is_absolute() {
                        path
                    } else {
                        self.cwd.join(path)
                    }
                }
            })
            .unwrap_or_else(|| self.cwd.clone());
        let result = run_command(
            "bash",
            &["-c".to_string(), command.to_string()],
            Some(&cwd),
            Duration::from_secs(timeout_secs),
        );
        match result {
            Ok(captured) => {
                let mut out = format!(
                    "exit_code: {}\n",
                    captured
                        .code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "timeout".into())
                );
                if captured.timed_out {
                    out.push_str(&format!("timed_out after {timeout_secs}s\n"));
                }
                if !captured.stdout.trim().is_empty() {
                    out.push_str("stdout:\n");
                    out.push_str(captured.stdout.trim_end());
                    out.push('\n');
                }
                if !captured.stderr.trim().is_empty() {
                    out.push_str("stderr:\n");
                    out.push_str(captured.stderr.trim_end());
                    out.push('\n');
                }
                let out = crate::process::truncate(&out, MAX_SHELL_OUTPUT);
                if captured.success {
                    ToolOutput::ok(out)
                } else {
                    ToolOutput::error(out)
                }
            }
            Err(error) => ToolOutput::error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> ToolPolicy {
        ToolPolicy::new(std::env::temp_dir(), "home", vec![], vec![])
    }

    #[test]
    fn runs_echo_and_reports_exit_code() {
        let tool = ShellTool::new(5, std::env::temp_dir());
        let output = tool.execute(&json!({"command": "echo hello-shell"}));
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("exit_code: 0"));
        assert!(output.content.contains("hello-shell"));
    }

    #[test]
    fn kills_commands_that_overrun_timeout() {
        let tool = ShellTool::new(5, std::env::temp_dir());
        let started = std::time::Instant::now();
        let output = tool.execute(&json!({"command": "sleep 30", "timeout_secs": 1}));
        assert!(output.is_error);
        assert!(output.content.contains("timed_out after 1s"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn policy_asks_for_sudo() {
        let allows = ShellTool::new(5, std::env::temp_dir())
            .decision(&json!({"command": "echo ok"}), &policy());
        assert_eq!(allows, Decision::Allow);
        let asks = ShellTool::new(5, std::env::temp_dir())
            .decision(&json!({"command": "sudo -n true"}), &policy());
        assert_eq!(asks, Decision::Ask);
    }
}

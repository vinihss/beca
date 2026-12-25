use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::run_command;
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_SUMMARY_CHARS: usize = 300;
const MAX_BODY_CHARS: usize = 4000;
const MAX_TIMEOUT_MS: u64 = 600_000;

/// Sends a desktop notification through `notify-send` (D-Bus
/// `org.freedesktop.Notifications`, handled by Beca's notify stack or another
/// notification daemon).
pub struct NotifyTool {
    pub notify_send: PathBuf,
}

impl Default for NotifyTool {
    fn default() -> Self {
        Self {
            notify_send: PathBuf::from("notify-send"),
        }
    }
}

impl NotifyTool {
    pub fn with_binary(path: impl Into<PathBuf>) -> Self {
        Self {
            notify_send: path.into(),
        }
    }
}

impl Tool for NotifyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_notify".into(),
            description:
                "Sends a desktop notification (title, optional body, urgency and timeout).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "summary": {"type": "string", "description": "Notification title/summary"},
                    "body": {"type": "string", "description": "Optional notification body"},
                    "urgency": {"type": "string", "enum": ["low", "normal", "critical"], "description": "Urgency level (default normal)"},
                    "timeout_ms": {"type": "integer", "description": "Expire timeout in milliseconds (0 = server default, max 600000)"},
                    "icon": {"type": "string", "description": "Optional icon name or path"}
                },
                "required": ["summary"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(summary) = args
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|summary| !summary.is_empty())
        else {
            return ToolOutput::error("missing required argument: summary");
        };
        let summary: String = summary.chars().take(MAX_SUMMARY_CHARS).collect();
        let body: String = args
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(MAX_BODY_CHARS)
            .collect();
        let urgency = match args
            .get("urgency")
            .and_then(Value::as_str)
            .unwrap_or("normal")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "normal" => "normal",
            "low" => "low",
            "critical" => "critical",
            other => {
                return ToolOutput::error(format!(
                    "invalid urgency: {other} (expected low, normal or critical)"
                ));
            }
        };
        let timeout = match args.get("timeout_ms") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_u64() {
                Some(ms) => Some(ms.min(MAX_TIMEOUT_MS)),
                None => return ToolOutput::error("timeout_ms must be a non-negative integer"),
            },
        };
        let icon = args
            .get("icon")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|icon| !icon.is_empty());

        let mut command_args: Vec<String> =
            vec!["--app-name=Beca".into(), format!("--urgency={urgency}")];
        if let Some(ms) = timeout {
            command_args.push(format!("--expire-time={ms}"));
        }
        if let Some(icon) = icon {
            command_args.push(format!("--icon={icon}"));
        }
        command_args.push("--".into());
        command_args.push(summary);
        if !body.is_empty() {
            command_args.push(body);
        }

        let binary = self.notify_send.to_string_lossy().into_owned();
        match run_command(&binary, &command_args, None, Duration::from_secs(5)) {
            Ok(captured) if captured.success => ToolOutput::ok("notification sent"),
            Ok(captured) => {
                let detail = format!("{}{}", captured.stderr.trim(), captured.stdout.trim());
                if captured.timed_out {
                    ToolOutput::error("notify-send timed out")
                } else if detail.is_empty() {
                    ToolOutput::error(format!(
                        "notify-send failed with exit code {:?}",
                        captured.code
                    ))
                } else {
                    ToolOutput::error(format!("notify-send failed: {detail}"))
                }
            }
            Err(error) => ToolOutput::error(format!("could not run notify-send: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_notify(dir: &std::path::Path, out: &std::path::Path) -> NotifyTool {
        let script = dir.join("notify-send");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
                out.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        NotifyTool::with_binary(script)
    }

    #[test]
    fn builds_notify_send_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("args.txt");
        let tool = fake_notify(dir.path(), &out);
        let result = tool.execute(&json!({
            "summary": "Build pronto",
            "body": "Tudo verde",
            "urgency": "critical",
            "timeout_ms": 5000,
            "icon": "dialog-information"
        }));
        assert!(!result.is_error, "{}", result.content);
        let seen = std::fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = seen.lines().collect();
        assert_eq!(lines[0], "--app-name=Beca");
        assert_eq!(lines[1], "--urgency=critical");
        assert_eq!(lines[2], "--expire-time=5000");
        assert_eq!(lines[3], "--icon=dialog-information");
        assert_eq!(lines[4], "--");
        assert_eq!(lines[5], "Build pronto");
        assert_eq!(lines[6], "Tudo verde");
    }

    #[test]
    fn validates_arguments_and_reports_failure() {
        let tool = NotifyTool::default();
        assert!(tool.execute(&json!({})).is_error);
        assert!(
            tool.execute(&json!({"summary": "x", "urgency": "urgent"}))
                .is_error
        );
        let dir = tempfile::tempdir().unwrap();
        let failing = NotifyTool::with_binary(dir.path().join("missing-notify-send"));
        let out = failing.execute(&json!({"summary": "x"}));
        assert!(out.is_error);
        assert!(out.content.contains("notify-send"));
    }
}

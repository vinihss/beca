use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::{run_command, truncate};
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_ARGS: usize = 24;
const MAX_ARG_CHARS: usize = 2048;
const MAX_OUTPUT: usize = 16 * 1024;

/// Runs a Beca shell module action (`beca mod <module>:<action> [args...]`).
#[derive(Default)]
pub struct BecaModTool {
    pub binary: Option<PathBuf>,
}

impl BecaModTool {
    pub fn with_binary(path: impl Into<PathBuf>) -> Self {
        Self {
            binary: Some(path.into()),
        }
    }

    fn binary(&self) -> PathBuf {
        self.binary
            .clone()
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| PathBuf::from("beca"))
    }
}

fn split_target(target: &str) -> Option<(&str, &str)> {
    let (module, action) = target.split_once(':')?;
    let valid = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    };
    (valid(module) && valid(action) && !action.contains(':')).then_some((module, action))
}

impl Tool for BecaModTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_mod".into(),
            description: "Runs a Beca shell action via `beca mod <module>:<action> [args...]` (e.g. `osd:show`, `notify:dnd`, `bar:show-top`, `launcher:show`, `voice:wake`, `alert:show`). Cannot control the `ai` module."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "target": {"type": "string", "description": "Module action in <module>:<action> form"},
                    "args": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Optional action arguments"
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(target) = args
            .get("target")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|target| !target.is_empty())
        else {
            return ToolOutput::error("missing required argument: target");
        };
        let Some((module, _action)) = split_target(target) else {
            return ToolOutput::error(format!(
                "invalid target: {target} (expected <module>:<action>, e.g. notify:dnd)"
            ));
        };
        if module.eq_ignore_ascii_case("ai") {
            return ToolOutput::error(
                "beca_mod cannot control the `ai` module from inside the agent",
            );
        }
        let mut extra: Vec<String> = Vec::new();
        if let Some(value) = args.get("args") {
            let Some(items) = value.as_array() else {
                return ToolOutput::error("args must be an array of strings");
            };
            if items.len() > MAX_ARGS {
                return ToolOutput::error(format!("too many args (max {MAX_ARGS})"));
            }
            for item in items {
                let Some(text) = item.as_str() else {
                    return ToolOutput::error("args must be an array of strings");
                };
                if text.chars().count() > MAX_ARG_CHARS {
                    return ToolOutput::error(format!(
                        "argument too long (max {MAX_ARG_CHARS} characters)"
                    ));
                }
                extra.push(text.to_string());
            }
        }

        let mut command_args = vec!["mod".to_string(), "--".to_string(), target.to_string()];
        command_args.extend(extra);
        let binary = self.binary();
        let bin = binary.to_string_lossy().into_owned();
        match run_command(&bin, &command_args, None, Duration::from_secs(15)) {
            Ok(captured) => {
                let stdout = captured.stdout.trim();
                let stderr = captured.stderr.trim();
                if captured.success {
                    ToolOutput::ok(if stdout.is_empty() {
                        "ok".to_string()
                    } else {
                        truncate(stdout, MAX_OUTPUT)
                    })
                } else if captured.timed_out {
                    ToolOutput::error(format!("beca mod {target} timed out after 15s"))
                } else if stdout.is_empty() && stderr.is_empty() {
                    ToolOutput::error(format!(
                        "beca mod {target} failed with exit code {:?}",
                        captured.code
                    ))
                } else {
                    let raw = if stderr.is_empty() {
                        stdout.to_string()
                    } else if stdout.is_empty() {
                        stderr.to_string()
                    } else {
                        format!("{stdout}\n{stderr}")
                    };
                    ToolOutput::error(truncate(&raw, MAX_OUTPUT))
                }
            }
            Err(error) => ToolOutput::error(format!("could not run beca: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_beca(dir: &std::path::Path, log: &std::path::Path, exit: i32) -> BecaModTool {
        let script = dir.join("beca");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '{{\"ok\":true}}\\n'\nexit {exit}\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        BecaModTool::with_binary(script)
    }

    #[test]
    fn invokes_beca_mod_with_structured_args() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.txt");
        let tool = fake_beca(dir.path(), &log, 0);
        let out = tool.execute(&json!({
            "target": "alert:show",
            "args": ["olá mundo", "--timeout-ms", "1500"]
        }));
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("\"ok\":true"));
        let seen = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = seen.lines().collect();
        assert_eq!(
            lines,
            vec![
                "mod",
                "--",
                "alert:show",
                "olá mundo",
                "--timeout-ms",
                "1500"
            ]
        );
    }

    #[test]
    fn rejects_ai_module_and_invalid_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let tool = fake_beca(dir.path(), &dir.path().join("log"), 0);
        for args in [
            json!({}),
            json!({"target": "alert"}),
            json!({"target": "alert:show:now"}),
            json!({"target": "alert show"}),
            json!({"target": "ai:show"}),
            json!({"target": "AI:new-session"}),
            json!({"target": "notify:dnd", "args": "toggle"}),
        ] {
            assert!(tool.execute(&args).is_error, "should reject {args}");
        }
    }

    #[test]
    fn reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        let tool = fake_beca(dir.path(), &dir.path().join("log"), 3);
        let out = tool.execute(&json!({"target": "notify:status"}));
        assert!(out.is_error);
        assert!(out.content.contains("\"ok\":true"));
    }
}

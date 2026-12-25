use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::policy::{Decision, ToolPolicy};
use crate::process::{run_command, run_command_with_input_silent, truncate};
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Reads and writes the Wayland/X11 clipboard using `wl-paste`/`wl-copy` with
/// `xclip`/`xsel` fallbacks.
pub struct ClipboardTool {
    pub wl_paste: PathBuf,
    pub wl_copy: PathBuf,
    pub xclip: PathBuf,
    pub xsel: PathBuf,
    pub ask_on_read: bool,
}

impl ClipboardTool {
    pub fn new(ask_on_read: bool) -> Self {
        Self {
            wl_paste: PathBuf::from("wl-paste"),
            wl_copy: PathBuf::from("wl-copy"),
            xclip: PathBuf::from("xclip"),
            xsel: PathBuf::from("xsel"),
            ask_on_read,
        }
    }
}

impl Tool for ClipboardTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_clipboard".into(),
            description: "Reads or writes the desktop clipboard. Actions: `read` (returns the current text) or `write` (sets `text`)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["read", "write"]},
                    "text": {"type": "string", "description": "Text to copy (action=write)"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, _policy: &ToolPolicy) -> Decision {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if action == "read" && self.ask_on_read {
            Decision::Ask
        } else {
            Decision::Allow
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(action) = args
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|action| !action.is_empty())
        else {
            return ToolOutput::error("missing required argument: action");
        };
        match action {
            "read" => self.read(),
            "write" => {
                let Some(text) = args.get("text").and_then(Value::as_str) else {
                    return ToolOutput::error("missing required argument for write: text");
                };
                if text.len() > MAX_CLIPBOARD_BYTES {
                    return ToolOutput::error(format!(
                        "text too large ({} bytes > {MAX_CLIPBOARD_BYTES})",
                        text.len()
                    ));
                }
                self.write(text)
            }
            other => ToolOutput::error(format!(
                "unknown beca_clipboard action: {other} (expected read or write)"
            )),
        }
    }
}

impl ClipboardTool {
    fn read(&self) -> ToolOutput {
        let timeout = Duration::from_secs(2);
        let candidates: [(&PathBuf, &[&str]); 3] = [
            (&self.wl_paste, &["--no-newline"]),
            (&self.xclip, &["-o", "-selection", "clipboard"]),
            (&self.xsel, &["--clipboard", "--output"]),
        ];
        let mut errors: Vec<String> = Vec::new();
        for (binary, args) in candidates {
            let bin = binary.to_string_lossy().into_owned();
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            match run_command(&bin, &owned, None, timeout) {
                Ok(captured) if captured.success => {
                    if captured.stdout.is_empty() {
                        return ToolOutput::ok("(empty clipboard)");
                    }
                    return ToolOutput::ok(truncate(&captured.stdout, MAX_OUTPUT_BYTES));
                }
                Ok(captured) => {
                    let detail = captured.stderr.trim().to_string();
                    if detail.to_lowercase().contains("nothing is copied") {
                        return ToolOutput::ok("(empty clipboard)");
                    }
                    if captured.timed_out {
                        errors.push(format!("{bin}: timed out"));
                    } else if !detail.is_empty() {
                        errors.push(format!("{bin}: {detail}"));
                    } else {
                        errors.push(format!("{bin}: exit code {:?}", captured.code));
                    }
                }
                Err(error) => errors.push(format!("{bin}: {error}")),
            }
        }
        ToolOutput::error(format!("could not read clipboard: {}", errors.join("; ")))
    }

    fn write(&self, text: &str) -> ToolOutput {
        let timeout = Duration::from_secs(3);
        let candidates: [(&PathBuf, &[&str]); 3] = [
            (&self.wl_copy, &[]),
            (&self.xclip, &["-selection", "clipboard"]),
            (&self.xsel, &["--clipboard", "--input"]),
        ];
        let mut errors: Vec<String> = Vec::new();
        for (binary, args) in candidates {
            let bin = binary.to_string_lossy().into_owned();
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            match run_command_with_input_silent(&bin, &owned, text.as_bytes(), timeout) {
                Ok(captured) if captured.success => return ToolOutput::ok("clipboard updated"),
                Ok(captured) => {
                    if captured.timed_out {
                        errors.push(format!("{bin}: timed out"));
                    } else {
                        errors.push(format!("{bin}: exit code {:?}", captured.code));
                    }
                }
                Err(error) => errors.push(format!("{bin}: {error}")),
            }
        }
        ToolOutput::error(format!("could not write clipboard: {}", errors.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(path: &std::path::Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn reads_and_writes_clipboard_via_fake_wayland_tools() {
        let dir = tempfile::tempdir().unwrap();
        let paste = dir.path().join("wl-paste");
        let copy = dir.path().join("wl-copy");
        script(&paste, "#!/bin/sh\nprintf 'conteúdo da área'\n");
        script(&copy, "#!/bin/sh\ncat > \"$STORE\"\n");
        // Fake write needs a store path: embed it directly in the script.
        let stored = dir.path().join("clip.txt");
        script(&copy, &format!("#!/bin/sh\ncat > '{}'\n", stored.display()));
        let tool = ClipboardTool {
            wl_paste: paste,
            wl_copy: copy,
            xclip: dir.path().join("missing-xclip"),
            xsel: dir.path().join("missing-xsel"),
            ask_on_read: true,
        };
        let read = tool.execute(&json!({"action": "read"}));
        assert!(!read.is_error, "{}", read.content);
        assert_eq!(read.content, "conteúdo da área");
        let write = tool.execute(&json!({"action": "write", "text": "novo texto"}));
        assert!(!write.is_error, "{}", write.content);
        assert_eq!(std::fs::read_to_string(&stored).unwrap(), "novo texto");
    }

    #[test]
    fn read_can_require_confirmation_by_config() {
        let tool = ClipboardTool::new(false);
        let policy = ToolPolicy::new(std::env::temp_dir(), "home", vec![], vec![]);
        assert_eq!(
            tool.decision(&json!({"action": "read"}), &policy),
            Decision::Allow
        );
        assert_eq!(
            tool.decision(&json!({"action": "write"}), &policy),
            Decision::Allow
        );
        let asking = ClipboardTool::new(true);
        assert_eq!(
            asking.decision(&json!({"action": "read"}), &policy),
            Decision::Ask
        );
        assert_eq!(
            asking.decision(&json!({"action": "write"}), &policy),
            Decision::Allow
        );
    }

    #[test]
    fn validates_arguments_and_reports_missing_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ClipboardTool {
            wl_paste: dir.path().join("none1"),
            wl_copy: dir.path().join("none2"),
            xclip: dir.path().join("none3"),
            xsel: dir.path().join("none4"),
            ask_on_read: true,
        };
        assert!(tool.execute(&json!({})).is_error);
        assert!(tool.execute(&json!({"action": "nope"})).is_error);
        assert!(tool.execute(&json!({"action": "write"})).is_error);
        let read = tool.execute(&json!({"action": "read"}));
        assert!(read.is_error);
        assert!(read.content.contains("could not read clipboard"));
    }
}

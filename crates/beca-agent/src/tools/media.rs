use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::{Captured, run_command};
use crate::tool::{Tool, ToolDefinition, ToolOutput};

/// Controls media players through `playerctl` (MPRIS).
pub struct MediaTool {
    pub playerctl: PathBuf,
}

impl Default for MediaTool {
    fn default() -> Self {
        Self {
            playerctl: PathBuf::from("playerctl"),
        }
    }
}

impl MediaTool {
    fn run(&self, args: &[String]) -> Result<Captured, String> {
        let binary = self.playerctl.to_string_lossy().into_owned();
        run_command(&binary, args, None, Duration::from_secs(3))
    }

    fn base_args(player: Option<&str>) -> Vec<String> {
        match player.map(str::trim).filter(|player| !player.is_empty()) {
            Some(player) => vec![format!("--player={player}")],
            None => Vec::new(),
        }
    }

    fn error_from(captured: &Captured, action: &str) -> String {
        if captured.timed_out {
            return format!("playerctl {action} timed out");
        }
        let detail = captured.stderr.trim();
        if !detail.is_empty() {
            format!("playerctl {action} failed: {detail}")
        } else {
            format!(
                "playerctl {action} failed with exit code {:?}",
                captured.code
            )
        }
    }
}

impl Tool for MediaTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_media".into(),
            description: "Controls media playback through playerctl/MPRIS. Actions: `status` (playback state and metadata), `play`, `pause`, `play-pause`, `next`, `previous`, `stop`. Optional `player` selects a specific MPRIS player."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "play", "pause", "play-pause", "next", "previous", "stop"]
                    },
                    "player": {"type": "string", "description": "Optional player name (e.g. spotify, firefox)"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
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
        let player = args.get("player").and_then(Value::as_str);
        let mut command_args = Self::base_args(player);

        match action {
            "status" => {
                let mut status_args = command_args.clone();
                status_args.push("status".into());
                let status = match self.run(&status_args) {
                    Ok(captured) if captured.success => captured.stdout.trim().to_string(),
                    Ok(captured) => {
                        return ToolOutput::error(Self::error_from(&captured, "status"));
                    }
                    Err(error) => {
                        return ToolOutput::error(format!("could not run playerctl: {error}"));
                    }
                };
                let mut lines = vec![format!(
                    "status: {}",
                    if status.is_empty() {
                        "unknown"
                    } else {
                        &status
                    }
                )];
                let mut metadata_args = command_args.clone();
                metadata_args.extend([
                    "metadata".to_string(),
                    "--format".to_string(),
                    "{{artist}}\n{{title}}\n{{album}}".to_string(),
                ]);
                if let Ok(captured) = self.run(&metadata_args)
                    && captured.success
                {
                    let values: Vec<&str> = captured.stdout.lines().collect();
                    for (label, value) in ["artist", "title", "album"].into_iter().zip(values) {
                        let value = value.trim();
                        if !value.is_empty() {
                            lines.push(format!("{label}: {value}"));
                        }
                    }
                }
                ToolOutput::ok(lines.join("\n"))
            }
            "play" | "pause" | "play-pause" | "next" | "previous" | "stop" => {
                command_args.push(action.to_string());
                match self.run(&command_args) {
                    Ok(captured) if captured.success => {
                        let printed = captured.stdout.trim();
                        if printed.is_empty() {
                            ToolOutput::ok(format!("{action}: ok"))
                        } else {
                            ToolOutput::ok(format!("{action}: {printed}"))
                        }
                    }
                    Ok(captured) => ToolOutput::error(Self::error_from(&captured, action)),
                    Err(error) => ToolOutput::error(format!("could not run playerctl: {error}")),
                }
            }
            other => ToolOutput::error(format!(
                "unknown beca_media action: {other} (expected status, play, pause, play-pause, next, previous or stop)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_playerctl(dir: &std::path::Path, log: &std::path::Path) -> MediaTool {
        let script = dir.join("playerctl");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case "$*" in
  *"metadata --format"*) printf 'Artista\nMúsica\nÁlbum\n' ;;
  *status*) printf 'Playing\n' ;;
  *) : ;;
esac
"#,
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        MediaTool { playerctl: script }
    }

    #[test]
    fn status_reports_metadata_and_actions_pass_player() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls.txt");
        let tool = fake_playerctl(dir.path(), &log);
        let status = tool.execute(&json!({"action": "status", "player": "spotify"}));
        assert!(!status.is_error, "{}", status.content);
        assert!(status.content.contains("status: Playing"));
        assert!(status.content.contains("artist: Artista"));
        assert!(status.content.contains("title: Música"));
        assert!(status.content.contains("album: Álbum"));
        let next = tool.execute(&json!({"action": "next", "player": "spotify"}));
        assert!(!next.is_error, "{}", next.content);
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("--player=spotify status"));
        assert!(calls.contains("--player=spotify next"));
    }

    #[test]
    fn validates_arguments_and_reports_missing_player() {
        let dir = tempfile::tempdir().unwrap();
        let tool = MediaTool {
            playerctl: dir.path().join("none"),
        };
        assert!(tool.execute(&json!({})).is_error);
        assert!(tool.execute(&json!({"action": "dance"})).is_error);
        let out = tool.execute(&json!({"action": "play"}));
        assert!(out.is_error);
        assert!(out.content.contains("playerctl"));
    }
}

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::process::run_command;
use crate::tool::{Tool, ToolDefinition, ToolOutput};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Output,
    Input,
}

impl Target {
    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value
            .unwrap_or("output")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "output" | "sink" => Ok(Self::Output),
            "input" | "source" | "mic" => Ok(Self::Input),
            other => Err(format!(
                "invalid target: {other} (expected output or input)"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Output => "output",
            Self::Input => "input",
        }
    }

    fn wpctl_id(self) -> &'static str {
        match self {
            Self::Output => "@DEFAULT_AUDIO_SINK@",
            Self::Input => "@DEFAULT_AUDIO_SOURCE@",
        }
    }

    fn pactl_id(self) -> &'static str {
        match self {
            Self::Output => "@DEFAULT_SINK@",
            Self::Input => "@DEFAULT_SOURCE@",
        }
    }

    fn pactl_volume_cmd(self) -> &'static str {
        match self {
            Self::Output => "get-sink-volume",
            Self::Input => "get-source-volume",
        }
    }

    fn pactl_mute_cmd(self) -> &'static str {
        match self {
            Self::Output => "get-sink-mute",
            Self::Input => "get-source-mute",
        }
    }

    fn pactl_set_volume_cmd(self) -> &'static str {
        match self {
            Self::Output => "set-sink-volume",
            Self::Input => "set-source-volume",
        }
    }

    fn pactl_set_mute_cmd(self) -> &'static str {
        match self {
            Self::Output => "set-sink-mute",
            Self::Input => "set-source-mute",
        }
    }
}

struct VolumeStatus {
    volume: i32,
    muted: bool,
}

/// Reads and adjusts output/input volume through PipeWire (`wpctl`) with a
/// PulseAudio (`pactl`) fallback.
pub struct AudioTool {
    pub wpctl: PathBuf,
    pub pactl: PathBuf,
}

impl Default for AudioTool {
    fn default() -> Self {
        Self {
            wpctl: PathBuf::from("wpctl"),
            pactl: PathBuf::from("pactl"),
        }
    }
}

impl AudioTool {
    fn run(&self, binary: &Path, args: &[String]) -> Result<crate::process::Captured, String> {
        let bin = binary.to_string_lossy().into_owned();
        run_command(&bin, args, None, Duration::from_secs(2))
    }

    fn read_status(&self, target: Target) -> Result<VolumeStatus, String> {
        let wpctl_args = vec!["get-volume".to_string(), target.wpctl_id().to_string()];
        let wpctl_error = match self.run(&self.wpctl, &wpctl_args) {
            Ok(captured) if captured.success => {
                let muted = captured.stdout.contains("[MUTED]");
                let volume = captured
                    .stdout
                    .split_whitespace()
                    .find_map(|token| token.parse::<f32>().ok())
                    .map(|volume| (volume * 100.0).round() as i32)
                    .ok_or_else(|| "unexpected wpctl output".to_string())?;
                return Ok(VolumeStatus { volume, muted });
            }
            Ok(captured) => format!(
                "wpctl: {}",
                if captured.stderr.trim().is_empty() {
                    format!("exit code {:?}", captured.code)
                } else {
                    captured.stderr.trim().to_string()
                }
            ),
            Err(error) => format!("wpctl: {error}"),
        };

        let volume_args = vec![
            target.pactl_volume_cmd().to_string(),
            target.pactl_id().to_string(),
        ];
        let volume_out = self
            .run(&self.pactl, &volume_args)
            .map_err(|error| format!("{wpctl_error}; pactl: {error}"))?;
        if !volume_out.success {
            return Err(format!(
                "{wpctl_error}; pactl: {}",
                if volume_out.stderr.trim().is_empty() {
                    format!("exit code {:?}", volume_out.code)
                } else {
                    volume_out.stderr.trim().to_string()
                }
            ));
        }
        let volume = volume_out
            .stdout
            .split('%')
            .next()
            .and_then(|head| head.split_whitespace().last())
            .and_then(|value| value.parse::<i32>().ok())
            .ok_or_else(|| "unexpected pactl volume output".to_string())?;
        let mute_args = vec![
            target.pactl_mute_cmd().to_string(),
            target.pactl_id().to_string(),
        ];
        let muted = self
            .run(&self.pactl, &mute_args)
            .map(|captured| captured.stdout.contains("yes"))
            .unwrap_or(false);
        Ok(VolumeStatus { volume, muted })
    }

    fn apply_volume(&self, target: Target, percent: f64) -> Result<(), String> {
        let wpctl_args = vec![
            "set-volume".to_string(),
            target.wpctl_id().to_string(),
            format!("{:.3}", percent / 100.0),
        ];
        let wpctl_error = match self.run(&self.wpctl, &wpctl_args) {
            Ok(captured) if captured.success => return Ok(()),
            Ok(captured) => format!(
                "wpctl: {}",
                if captured.stderr.trim().is_empty() {
                    format!("exit code {:?}", captured.code)
                } else {
                    captured.stderr.trim().to_string()
                }
            ),
            Err(error) => format!("wpctl: {error}"),
        };
        let pactl_args = vec![
            target.pactl_set_volume_cmd().to_string(),
            target.pactl_id().to_string(),
            format!("{:.0}%", percent),
        ];
        match self.run(&self.pactl, &pactl_args) {
            Ok(captured) if captured.success => Ok(()),
            Ok(captured) => Err(format!(
                "{wpctl_error}; pactl: {}",
                if captured.stderr.trim().is_empty() {
                    format!("exit code {:?}", captured.code)
                } else {
                    captured.stderr.trim().to_string()
                }
            )),
            Err(error) => Err(format!("{wpctl_error}; pactl: {error}")),
        }
    }

    fn apply_mute(&self, target: Target, muted: Option<bool>) -> Result<(), String> {
        let state = match muted {
            Some(true) => "1",
            Some(false) => "0",
            None => "toggle",
        };
        let wpctl_args = vec![
            "set-mute".to_string(),
            target.wpctl_id().to_string(),
            state.to_string(),
        ];
        let wpctl_error = match self.run(&self.wpctl, &wpctl_args) {
            Ok(captured) if captured.success => return Ok(()),
            Ok(captured) => format!(
                "wpctl: {}",
                if captured.stderr.trim().is_empty() {
                    format!("exit code {:?}", captured.code)
                } else {
                    captured.stderr.trim().to_string()
                }
            ),
            Err(error) => format!("wpctl: {error}"),
        };
        let pactl_args = vec![
            target.pactl_set_mute_cmd().to_string(),
            target.pactl_id().to_string(),
            state.to_string(),
        ];
        match self.run(&self.pactl, &pactl_args) {
            Ok(captured) if captured.success => Ok(()),
            Ok(captured) => Err(format!(
                "{wpctl_error}; pactl: {}",
                if captured.stderr.trim().is_empty() {
                    format!("exit code {:?}", captured.code)
                } else {
                    captured.stderr.trim().to_string()
                }
            )),
            Err(error) => Err(format!("{wpctl_error}; pactl: {error}")),
        }
    }

    fn report(&self, action: &str, target: Target) -> ToolOutput {
        match self.read_status(target) {
            Ok(status) => ToolOutput::ok(
                json!({
                    "action": action,
                    "target": target.as_str(),
                    "volume": status.volume,
                    "muted": status.muted
                })
                .to_string(),
            ),
            Err(error) => ToolOutput::error(format!(
                "{action} applied but could not read status: {error}"
            )),
        }
    }
}

impl Tool for AudioTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_audio".into(),
            description: "Controls desktop audio volume/mute (PipeWire wpctl, PulseAudio pactl fallback). Actions: `status`, `set_volume` (percent 0-150), `mute` (optional `muted` bool; omitted toggles). Target defaults to output; use `input` for microphone."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["status", "set_volume", "mute"]},
                    "target": {"type": "string", "enum": ["output", "input"], "description": "Audio device (default output)"},
                    "percent": {"type": "number", "description": "Volume percentage 0-150 (action=set_volume)"},
                    "muted": {"type": "boolean", "description": "Explicit mute state (action=mute; omit to toggle)"}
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
        let target = match Target::parse(args.get("target").and_then(Value::as_str)) {
            Ok(target) => target,
            Err(error) => return ToolOutput::error(error),
        };
        match action {
            "status" => match self.read_status(target) {
                Ok(status) => ToolOutput::ok(
                    json!({
                        "target": target.as_str(),
                        "volume": status.volume,
                        "muted": status.muted
                    })
                    .to_string(),
                ),
                Err(error) => ToolOutput::error(format!("audio status failed: {error}")),
            },
            "set_volume" => {
                let Some(percent) = args.get("percent").and_then(Value::as_f64) else {
                    return ToolOutput::error("missing required argument for set_volume: percent");
                };
                if !(0.0..=150.0).contains(&percent) {
                    return ToolOutput::error("percent must be between 0 and 150");
                }
                match self.apply_volume(target, percent) {
                    Ok(()) => self.report("set_volume", target),
                    Err(error) => ToolOutput::error(format!("set_volume failed: {error}")),
                }
            }
            "mute" => {
                let muted = match args.get("muted") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(value)) => Some(*value),
                    Some(_) => return ToolOutput::error("muted must be a boolean"),
                };
                match self.apply_mute(target, muted) {
                    Ok(()) => self.report("mute", target),
                    Err(error) => ToolOutput::error(format!("mute failed: {error}")),
                }
            }
            other => ToolOutput::error(format!(
                "unknown beca_audio action: {other} (expected status, set_volume or mute)"
            )),
        }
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
    fn status_set_volume_and_mute_with_fake_wpctl() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("vol");
        let muted_state = dir.path().join("muted");
        std::fs::write(&state, "0.50").unwrap();
        std::fs::write(&muted_state, "0").unwrap();
        let wpctl = dir.path().join("wpctl");
        script(
            &wpctl,
            &format!(
                r#"#!/bin/sh
STATE='{state}'
MUTED='{muted}'
case "$1" in
  get-volume)
    v=$(cat "$STATE")
    if [ "$(cat "$MUTED")" = "1" ]; then printf 'Volume: %s [MUTED]\n' "$v"; else printf 'Volume: %s\n' "$v"; fi
    ;;
  set-volume) printf '%s' "$3" > "$STATE" ;;
  set-mute)
    if [ "$3" = "toggle" ]; then
      if [ "$(cat "$MUTED")" = "1" ]; then printf '0' > "$MUTED"; else printf '1' > "$MUTED"; fi
    else
      printf '%s' "$3" > "$MUTED"
    fi
    ;;
  *) exit 2 ;;
esac
"#,
                state = state.display(),
                muted = muted_state.display()
            ),
        );
        let tool = AudioTool {
            wpctl,
            pactl: dir.path().join("missing-pactl"),
        };
        let status: Value =
            serde_json::from_str(&tool.execute(&json!({"action": "status"})).content).unwrap();
        assert_eq!(status["volume"], 50);
        assert_eq!(status["muted"], false);

        let set: Value = serde_json::from_str(
            &tool
                .execute(&json!({"action": "set_volume", "percent": 80}))
                .content,
        )
        .unwrap();
        assert_eq!(set["volume"], 80);

        let muted: Value =
            serde_json::from_str(&tool.execute(&json!({"action": "mute"})).content).unwrap();
        assert_eq!(muted["muted"], true);
        let unmuted: Value = serde_json::from_str(
            &tool
                .execute(&json!({"action": "mute", "muted": false}))
                .content,
        )
        .unwrap();
        assert_eq!(unmuted["muted"], false);
        assert!(
            tool.execute(&json!({"action": "set_volume", "percent": 200}))
                .is_error
        );
    }

    #[test]
    fn falls_back_to_pactl_when_wpctl_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let pct = dir.path().join("pct");
        let muted = dir.path().join("muted");
        std::fs::write(&pct, "40").unwrap();
        std::fs::write(&muted, "yes").unwrap();
        let pactl = dir.path().join("pactl");
        script(
            &pactl,
            &format!(
                r#"#!/bin/sh
PCT='{pct}'
MUTED='{muted}'
case "$1" in
  get-sink-volume) printf 'Volume: front-left: 65536 / %s%% / 0.00 dB\n' "$(cat "$PCT")" ;;
  get-sink-mute) printf 'Mute: %s\n' "$(cat "$MUTED")" ;;
  set-sink-volume) printf '%s' "$3" | tr -d '%%' > "$PCT" ;;
  set-sink-mute) printf '%s' "$3" > "$MUTED" ;;
  *) exit 2 ;;
esac
"#,
                pct = pct.display(),
                muted = muted.display()
            ),
        );
        let tool = AudioTool {
            wpctl: dir.path().join("missing-wpctl"),
            pactl,
        };
        let status: Value =
            serde_json::from_str(&tool.execute(&json!({"action": "status"})).content).unwrap();
        assert_eq!(status["volume"], 40);
        assert_eq!(status["muted"], true);
        let set = tool.execute(&json!({"action": "set_volume", "percent": 65}));
        assert!(!set.is_error, "{}", set.content);
        assert!(set.content.contains("\"volume\":65"));
    }

    #[test]
    fn validates_arguments() {
        let tool = AudioTool::default();
        assert!(tool.execute(&json!({})).is_error);
        assert!(tool.execute(&json!({"action": "nope"})).is_error);
        assert!(tool.execute(&json!({"action": "set_volume"})).is_error);
        assert!(
            tool.execute(&json!({"action": "status", "target": "speaker"}))
                .is_error
        );
    }
}

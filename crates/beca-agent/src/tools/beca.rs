use std::time::Duration;

use serde_json::{Value, json};

use crate::process::{run_command, truncate};
use crate::tool::{Tool, ToolDefinition, ToolOutput};

/// Launches a desktop application through the Beca app index (`beca-apps`).
pub struct LaunchAppTool;

impl Tool for LaunchAppTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_launch_app".into(),
            description:
                "Launches an installed desktop application by name (matches .desktop entries)."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "app": {"type": "string", "description": "Application name, e.g. firefox, code, spotify"}
                },
                "required": ["app"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(app) = args
            .get("app")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|app| !app.is_empty())
        else {
            return ToolOutput::error("missing required argument: app");
        };
        // Exact match first, then fuzzy search by name.
        match beca_apps::launch(app) {
            Ok(child) => ToolOutput::ok(format!("launched {} (pid {})", app, child.id())),
            Err(error) => {
                let candidates = beca_apps::search(app);
                if let Some(candidate) = candidates.first() {
                    match beca_apps::launch(&candidate.name) {
                        Ok(child) => ToolOutput::ok(format!(
                            "launched {} (pid {})",
                            candidate.name,
                            child.id()
                        )),
                        Err(error) => ToolOutput::error(format!(
                            "failed to launch {}: {error}",
                            candidate.name
                        )),
                    }
                } else {
                    ToolOutput::error(format!("app not found: {app} ({error})"))
                }
            }
        }
    }
}

/// Dispatches a Hyprland command through `hyprctl`.
pub struct HyprlandTool;

const MAX_HYPR_OUTPUT: usize = 8 * 1024;

impl Tool for HyprlandTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "beca_hyprland".into(),
            description: "Dispatches a Hyprland command, e.g. `workspace 2`, `focuswindow class:firefox`, `exec kitty`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "dispatch": {"type": "string", "description": "Arguments passed to `hyprctl dispatch`"}
                },
                "required": ["dispatch"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(dispatch) = args
            .get("dispatch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|dispatch| !dispatch.is_empty())
        else {
            return ToolOutput::error("missing required argument: dispatch");
        };
        let result = run_command(
            "hyprctl",
            &["dispatch".to_string(), dispatch.to_string()],
            None,
            Duration::from_secs(5),
        );
        match result {
            Ok(captured) => {
                let raw = format!("{}{}", captured.stdout.trim(), captured.stderr.trim());
                let out = truncate(&raw, MAX_HYPR_OUTPUT);
                if captured.success {
                    ToolOutput::ok(if out.is_empty() {
                        "ok".to_string()
                    } else {
                        out
                    })
                } else {
                    ToolOutput::error(format!("dispatch failed: {out}"))
                }
            }
            Err(error) => ToolOutput::error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_app_requires_name() {
        assert!(LaunchAppTool.execute(&json!({})).is_error);
    }

    #[test]
    fn hyprland_requires_dispatch() {
        assert!(HyprlandTool.execute(&json!({})).is_error);
    }
}

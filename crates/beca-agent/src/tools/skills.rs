use std::sync::Arc;

use serde_json::{Value, json};

use crate::process::truncate;
use crate::skills::SkillStore;
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_SKILL_OUTPUT: usize = 32 * 1024;

pub struct SkillTool {
    store: Arc<SkillStore>,
}

impl SkillTool {
    pub fn new(store: Arc<SkillStore>) -> Self {
        Self { store }
    }
}

impl Tool for SkillTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "skill".into(),
            description: "Lists and loads markdown skills/playbooks from the configured skills directories. Actions: list, load (name)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["list", "load"]},
                    "name": {"type": "string", "description": "Skill name (action=load)"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    fn execute(&self, arguments: &Value) -> ToolOutput {
        let Some(action) = arguments
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|action| !action.is_empty())
        else {
            return ToolOutput::error("missing required argument: action");
        };
        match action {
            "list" => {
                let catalog = self.store.catalog();
                if catalog.is_empty() {
                    return ToolOutput::ok("(no skills found)");
                }
                let lines: Vec<String> = catalog
                    .into_iter()
                    .map(|(name, description)| {
                        if description.trim().is_empty() {
                            format!("- {name}")
                        } else {
                            format!("- {name}: {}", description.trim())
                        }
                    })
                    .collect();
                ToolOutput::ok(lines.join("\n"))
            }
            "load" => {
                let Some(name) = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    return ToolOutput::error("missing required argument for load: name");
                };
                match self.store.load(name) {
                    Ok(skill) => {
                        let body = if skill.body.trim().is_empty() {
                            "(skill has no instructions)"
                        } else {
                            skill.body.trim()
                        };
                        ToolOutput::ok(truncate(body, MAX_SKILL_OUTPUT))
                    }
                    Err(error) => ToolOutput::error(error),
                }
            }
            other => ToolOutput::error(format!(
                "unknown skill action: {other} (expected list or load)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_loads_skills() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("deploy");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: deploy\ndescription: Publica\n---\nrode o deploy",
        )
        .unwrap();
        let tool = SkillTool::new(Arc::new(SkillStore::with_dirs(vec![
            dir.path().to_path_buf(),
        ])));
        let listed = tool.execute(&json!({"action": "list"}));
        assert!(listed.content.contains("deploy: Publica"));
        let loaded = tool.execute(&json!({"action": "load", "name": "deploy"}));
        assert!(!loaded.is_error);
        assert_eq!(loaded.content, "rode o deploy");
        assert!(
            tool.execute(&json!({"action": "load", "name": "../x"}))
                .is_error
        );
    }
}

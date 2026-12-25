use std::sync::Arc;

use serde_json::{Value, json};

use crate::memory::{MemoryEntry, MemoryStore};
use crate::tool::{Tool, ToolDefinition, ToolOutput};

pub struct MemoryTool {
    store: Arc<MemoryStore>,
}

impl MemoryTool {
    pub fn new(store: Arc<MemoryStore>) -> Self {
        Self { store }
    }
}

fn format_entries(entries: &[MemoryEntry]) -> String {
    if entries.is_empty() {
        return "(no memory entries)".into();
    }
    entries
        .iter()
        .map(|entry| format!("#{}: {}", entry.id, entry.content))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Tool for MemoryTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory".into(),
            description: "Persistent assistant memory (stored as JSON in the user state dir). Actions: add (content), search (query), list (optional limit), remove (id)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["add", "search", "list", "remove"]},
                    "content": {"type": "string", "description": "Fact to store (action=add)"},
                    "query": {"type": "string", "description": "Case-insensitive substring (action=search)"},
                    "id": {"type": "integer", "description": "Entry id (action=remove)"},
                    "limit": {"type": "integer", "description": "Max entries for list/search (default 20/50)"}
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
            "add" => {
                let Some(content) = arguments
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|content| !content.trim().is_empty())
                else {
                    return ToolOutput::error("missing required argument for add: content");
                };
                match self.store.add(content) {
                    Ok(message) => ToolOutput::ok(message),
                    Err(error) => ToolOutput::error(error),
                }
            }
            "search" => {
                let Some(query) = arguments
                    .get("query")
                    .and_then(Value::as_str)
                    .filter(|query| !query.trim().is_empty())
                else {
                    return ToolOutput::error("missing required argument for search: query");
                };
                let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
                match self.store.search(query, limit) {
                    Ok(entries) => ToolOutput::ok(format_entries(&entries)),
                    Err(error) => ToolOutput::error(error),
                }
            }
            "list" => {
                let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                match self.store.list(limit) {
                    Ok(entries) => ToolOutput::ok(format_entries(&entries)),
                    Err(error) => ToolOutput::error(error),
                }
            }
            "remove" => {
                let Some(id) = arguments.get("id").and_then(Value::as_u64) else {
                    return ToolOutput::error("missing required argument for remove: id");
                };
                match self.store.remove(id) {
                    Ok(message) => ToolOutput::ok(message),
                    Err(error) => ToolOutput::error(error),
                }
            }
            other => ToolOutput::error(format!(
                "unknown memory action: {other} (expected add, search, list or remove)"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_search_list_remove_via_tool() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MemoryStore::with_path(
            dir.path().join("memory.json"),
            10,
            5,
        ));
        let tool = MemoryTool::new(store);
        let added = tool.execute(&json!({"action": "add", "content": "gosta de chá"}));
        assert!(!added.is_error, "{}", added.content);
        let listed = tool.execute(&json!({"action": "list"}));
        assert!(listed.content.contains("gosta de chá"));
        let found = tool.execute(&json!({"action": "search", "query": "CHÁ"}));
        assert!(found.content.contains("#1"));
        let removed = tool.execute(&json!({"action": "remove", "id": 1}));
        assert!(!removed.is_error);
        assert!(tool.execute(&json!({"action": "remove", "id": 1})).is_error);
        assert!(tool.execute(&json!({"action": "nope"})).is_error);
    }
}

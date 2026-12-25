use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::policy::{Decision, ToolPolicy};
use crate::tool::{Tool, ToolDefinition, ToolOutput};

const MAX_READ_BYTES: usize = 256 * 1024;
const MAX_LIST_ENTRIES: usize = 400;
const MAX_GLOB_RESULTS: usize = 300;
const MAX_GREP_MATCHES: usize = 80;
const MAX_GREP_FILE_BYTES: u64 = 1024 * 1024;
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules"];

fn path_arg(args: &Value) -> Option<&str> {
    args.get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub(crate) fn resolve_home(raw: &str) -> PathBuf {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    if raw == "~" {
        return home_dir();
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        home_dir().join(path)
    }
}

fn display_path(path: &Path) -> String {
    let home = home_dir();
    let normalized = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    normalized
        .strip_prefix(&home)
        .map(|rel| rel.to_string_lossy().into_owned())
        .unwrap_or_else(|_| normalized.to_string_lossy().into_owned())
}

fn target_path(policy: &ToolPolicy, args: &Value) -> Option<PathBuf> {
    path_arg(args).map(|raw| policy.resolve(raw))
}

fn missing_path() -> ToolOutput {
    ToolOutput::error("missing required argument: path")
}

pub struct ReadTool;

impl Tool for ReadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_read".into(),
            description: "Reads a text file. Returns numbered lines. Relative paths resolve to $HOME; accepts `~`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "File path (absolute, relative to $HOME, or ~/...)"},
                    "offset": {"type": "integer", "description": "First line to return (1-based, default 1)"},
                    "limit": {"type": "integer", "description": "Maximum number of lines (default 400)"}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        target_path(policy, args)
            .map(|path| policy.decide_path(&path))
            .unwrap_or(Decision::Allow)
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(raw) = path_arg(args) else {
            return missing_path();
        };
        let path = resolve_home(raw);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => return ToolOutput::error(format!("cannot access {raw}: {error}")),
        };
        if metadata.is_dir() {
            return ToolOutput::error(format!("{raw} is a directory (use fs_list)"));
        }
        if metadata.len() > MAX_READ_BYTES as u64 {
            return ToolOutput::error(format!(
                "{raw} is too large ({} bytes > {MAX_READ_BYTES})",
                metadata.len()
            ));
        }
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => return ToolOutput::error(format!("cannot read {raw}: {error}")),
        };
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(400)
            .clamp(1, 2000) as usize;
        let total_lines = content.lines().count();
        let selected: Vec<String> = content
            .lines()
            .skip(offset - 1)
            .take(limit)
            .enumerate()
            .map(|(index, line)| format!("{:>5}: {}", offset + index, line))
            .collect();
        if selected.is_empty() {
            return ToolOutput::ok(format!(
                "(no lines: {raw} has {total_lines} lines, offset {offset})"
            ));
        }
        let mut out = selected.join("\n");
        let end = offset + selected.len() - 1;
        if end < total_lines {
            out.push_str(&format!(
                "\n…[showing lines {offset}-{end} of {total_lines}]"
            ));
        }
        ToolOutput::ok(out)
    }
}

pub struct ListTool;

impl Tool for ListTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_list".into(),
            description:
                "Lists a directory (default $HOME) with sizes. Skips .git, target and node_modules."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory (default $HOME)"},
                    "depth": {"type": "integer", "description": "Recursion depth 1-4 (default 1)"}
                },
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        target_path(policy, args)
            .map(|path| policy.decide_path(&path))
            .unwrap_or(Decision::Allow)
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let root = path_arg(args).map(resolve_home).unwrap_or_else(home_dir);
        let depth = args
            .get("depth")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .clamp(1, 4) as usize;
        let mut lines = Vec::new();
        collect_dir(&root, &root, depth, &mut lines);
        if lines.is_empty() {
            return ToolOutput::ok("(empty)");
        }
        if lines.len() > MAX_LIST_ENTRIES {
            lines.truncate(MAX_LIST_ENTRIES);
            lines.push(format!("…[truncated at {MAX_LIST_ENTRIES} entries]"));
        }
        ToolOutput::ok(lines.join("\n"))
    }
}

fn collect_dir(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
    if out.len() >= MAX_LIST_ENTRIES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        out.push(format!("{}/ (unreadable)", display_relative(root, dir)));
        return;
    };
    let mut items: Vec<_> = entries.flatten().collect();
    items.sort_by_key(|entry| entry.file_name());
    for entry in items {
        if out.len() >= MAX_LIST_ENTRIES {
            return;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let rel = display_relative(root, &path);
        if metadata.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            out.push(format!("{rel}/"));
            if depth > 1 {
                collect_dir(root, &path, depth - 1, out);
            }
        } else {
            out.push(format!("{rel} ({} bytes)", metadata.len()));
        }
    }
}

fn display_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(|rel| rel.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            if path == root {
                ".".into()
            } else {
                path.to_string_lossy().into_owned()
            }
        })
}

pub struct GlobTool;

impl Tool for GlobTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_glob".into(),
            description: "Finds files matching a glob pattern (e.g. `**/*.rs`), optionally under `path` (default $HOME)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Glob pattern, supports **"},
                    "path": {"type": "string", "description": "Base directory (default $HOME)"}
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        let mut decision = target_path(policy, args)
            .map(|path| policy.decide_path(&path))
            .unwrap_or(Decision::Allow);
        if let Some(pattern) = args.get("pattern").and_then(Value::as_str)
            && (pattern.starts_with('/') || pattern.starts_with('~'))
        {
            let cleaned = pattern.split('*').next().unwrap_or(pattern);
            if !cleaned.is_empty() {
                decision = policy.decide_path(&policy.resolve(cleaned));
            }
        }
        decision
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return ToolOutput::error("missing required argument: pattern");
        };
        let base = path_arg(args).map(resolve_home).unwrap_or_else(home_dir);
        let full = if pattern.starts_with('/') || pattern.starts_with('~') {
            resolve_home(pattern).to_string_lossy().into_owned()
        } else {
            base.join(pattern).to_string_lossy().into_owned()
        };
        let paths = match glob::glob(&full) {
            Ok(paths) => paths,
            Err(error) => return ToolOutput::error(format!("invalid glob pattern: {error}")),
        };
        let mut results: Vec<String> = Vec::new();
        for entry in paths.flatten() {
            let display = display_path(&entry);
            if SKIP_DIRS
                .iter()
                .any(|skip| display.split('/').any(|part| part == *skip))
            {
                continue;
            }
            if entry.is_dir() {
                continue;
            }
            results.push(display);
            if results.len() >= MAX_GLOB_RESULTS {
                break;
            }
        }
        if results.is_empty() {
            return ToolOutput::ok(format!("no files match {pattern}"));
        }
        results.sort();
        let truncated = results.len() >= MAX_GLOB_RESULTS;
        let mut out = results.join("\n");
        if truncated {
            out.push_str(&format!("\n…[truncated at {MAX_GLOB_RESULTS} results]"));
        }
        ToolOutput::ok(out)
    }
}

pub struct GrepTool;

impl Tool for GrepTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_grep".into(),
            description: "Literal text search across files under `path` (default $HOME), returning `path:line: text`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Text to search for (literal)"},
                    "path": {"type": "string", "description": "Base directory or file (default $HOME)"},
                    "ignore_case": {"type": "boolean", "description": "Case-insensitive search (default false)"}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        target_path(policy, args)
            .map(|path| policy.decide_path(&path))
            .unwrap_or(Decision::Allow)
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(query) = args
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.is_empty())
        else {
            return ToolOutput::error("missing required argument: query");
        };
        let ignore_case = args
            .get("ignore_case")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let root = path_arg(args).map(resolve_home).unwrap_or_else(home_dir);
        let mut matches = Vec::new();
        let mut scanned = 0usize;
        grep_path(&root, query, ignore_case, &mut matches, &mut scanned);
        if matches.is_empty() {
            return ToolOutput::ok(format!("no matches for {query:?}"));
        }
        let truncated = matches.len() >= MAX_GREP_MATCHES;
        let mut out = matches.join("\n");
        if truncated {
            out.push_str(&format!("\n…[truncated at {MAX_GREP_MATCHES} matches]"));
        }
        ToolOutput::ok(out)
    }
}

fn grep_path(
    path: &Path,
    query: &str,
    ignore_case: bool,
    matches: &mut Vec<String>,
    scanned: &mut usize,
) {
    if matches.len() >= MAX_GREP_MATCHES || *scanned >= 5000 {
        return;
    }
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if SKIP_DIRS.contains(&name.to_string_lossy().as_ref()) {
                continue;
            }
            grep_path(&entry.path(), query, ignore_case, matches, scanned);
            if matches.len() >= MAX_GREP_MATCHES || *scanned >= 5000 {
                return;
            }
        }
        return;
    }
    if metadata.len() > MAX_GREP_FILE_BYTES {
        return;
    }
    *scanned += 1;
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    let needle = if ignore_case {
        query.to_lowercase()
    } else {
        query.to_string()
    };
    for (index, line) in content.lines().enumerate() {
        let haystack = if ignore_case {
            line.to_lowercase()
        } else {
            line.to_string()
        };
        if haystack.contains(&needle) {
            let display = display_path(path);
            matches.push(format!("{display}:{}: {}", index + 1, line.trim()));
            if matches.len() >= MAX_GREP_MATCHES {
                return;
            }
        }
    }
}

pub struct WriteTool;

impl Tool for WriteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_write".into(),
            description:
                "Creates or overwrites a text file (atomic write, creates parent directories)."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        target_path(policy, args)
            .map(|path| policy.decide_path(&path))
            .unwrap_or(Decision::Allow)
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(raw) = path_arg(args) else {
            return missing_path();
        };
        let Some(content) = args.get("content").and_then(Value::as_str) else {
            return ToolOutput::error("missing required argument: content");
        };
        let path = resolve_home(raw);
        match atomic_write(&path, content) {
            Ok(_) => ToolOutput::ok(format!("wrote {} bytes to {raw}", content.len())),
            Err(error) => ToolOutput::error(format!("write failed: {error}")),
        }
    }
}

pub struct EditTool;

impl Tool for EditTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_edit".into(),
            description: "Replaces exact text in a file. `old` must match exactly once unless `replace_all` is true."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old": {"type": "string", "description": "Exact text to find"},
                    "new": {"type": "string", "description": "Replacement text"},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"}
                },
                "required": ["path", "old", "new"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, args: &Value, policy: &ToolPolicy) -> Decision {
        target_path(policy, args)
            .map(|path| policy.decide_path(&path))
            .unwrap_or(Decision::Allow)
    }

    fn execute(&self, args: &Value) -> ToolOutput {
        let Some(raw) = path_arg(args) else {
            return missing_path();
        };
        let Some(old) = args
            .get("old")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return ToolOutput::error("missing or empty required argument: old");
        };
        let Some(new) = args.get("new").and_then(Value::as_str) else {
            return ToolOutput::error("missing required argument: new");
        };
        let replace_all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let path = resolve_home(raw);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => return ToolOutput::error(format!("cannot read {raw}: {error}")),
        };
        let count = content.matches(old).count();
        if count == 0 {
            return ToolOutput::error(format!("old text not found in {raw}"));
        }
        if count > 1 && !replace_all {
            return ToolOutput::error(format!(
                "old text matches {count} times in {raw}; add context or set replace_all"
            ));
        }
        let updated = if replace_all {
            content.replace(old, new)
        } else {
            content.replacen(old, new, 1)
        };
        match atomic_write(&path, &updated) {
            Ok(_) => ToolOutput::ok(format!("replaced {count} occurrence(s) in {raw}")),
            Err(error) => ToolOutput::error(format!("write failed: {error}")),
        }
    }
}

pub(crate) fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = path.with_file_name(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&tmp, content)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn read_list_glob_grep_use_home_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello\nworld\n").unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/b.rs"), "fn hello() {}\n").unwrap();

        let read = ReadTool
            .execute(&json!({"path": dir.path().join("a.txt").to_string_lossy(), "limit": 1}));
        assert!(!read.is_error);
        assert!(read.content.contains("1: hello"));
        assert!(read.content.contains("showing lines 1-1 of 2"));

        let list = ListTool.execute(&json!({"path": dir.path().to_string_lossy()}));
        assert!(list.content.contains("a.txt"));
        assert!(list.content.contains("sub/"));

        let globbed =
            GlobTool.execute(&json!({"path": dir.path().to_string_lossy(), "pattern": "**/*.rs"}));
        assert!(globbed.content.contains("sub/b.rs"));

        let grepped =
            GrepTool.execute(&json!({"path": dir.path().to_string_lossy(), "query": "hello"}));
        assert!(grepped.content.contains("sub/b.rs:1:"));
    }

    #[test]
    fn write_and_edit_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/file.txt");
        let raw = path.to_string_lossy().to_string();
        let write = WriteTool.execute(&json!({"path": raw, "content": "one two one"}));
        assert!(!write.is_error, "{}", write.content);

        let ambiguous = EditTool.execute(&json!({"path": raw, "old": "one", "new": "1"}));
        assert!(ambiguous.is_error);
        assert!(ambiguous.content.contains("matches 2 times"));

        let edited =
            EditTool.execute(&json!({"path": raw, "old": "one", "new": "1", "replace_all": true}));
        assert!(!edited.is_error, "{}", edited.content);
        assert_eq!(fs::read_to_string(&path).unwrap(), "1 two 1");
    }

    #[test]
    fn read_refuses_missing_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().to_string_lossy().to_string();
        assert!(ReadTool.execute(&json!({"path": raw})).is_error);
        let missing = ReadTool.execute(&json!({"path": dir.path().join("nope").to_string_lossy()}));
        assert!(missing.is_error);
    }
}

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::policy::{Decision, ToolPolicy};
use crate::tool::{Tool, ToolDefinition, ToolOutput};
use crate::tools::fs::{atomic_write, resolve_home};

#[derive(Debug, Clone, PartialEq)]
enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

#[derive(Debug, Clone, PartialEq)]
struct Hunk {
    lines: Vec<HunkLine>,
}

#[derive(Debug, Clone, PartialEq)]
enum PatchOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<Hunk>,
    },
}

pub struct PatchTool;

impl Tool for PatchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "fs_patch".into(),
            description: "Applies a multi-file patch after validating everything (no partial writes on validation errors). Format: `*** Begin Patch`, then sections `*** Add File: path` (lines prefixed with `+`), `*** Update File: path` with context lines prefixed by space, removals by `-`, additions by `+`, optional `@@` hunk separators and optional `*** Move to: new_path`, `*** Delete File: path`, then `*** End Patch`. Paths resolve relative to $HOME, absolute or `~/...`."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "patch": {"type": "string", "description": "Patch text in `*** Begin Patch` format"}
                },
                "required": ["patch"],
                "additionalProperties": false
            }),
        }
    }

    fn decision(&self, arguments: &Value, policy: &ToolPolicy) -> Decision {
        let patch = arguments.get("patch").and_then(Value::as_str).unwrap_or("");
        let mut decision = Decision::Allow;
        for raw in policy_paths(patch) {
            decision = decision.max(policy.decide_path(&policy.resolve(&raw)));
            if decision == Decision::Deny {
                break;
            }
        }
        decision
    }

    fn execute(&self, arguments: &Value) -> ToolOutput {
        let Some(patch) = arguments
            .get("patch")
            .and_then(Value::as_str)
            .filter(|patch| !patch.trim().is_empty())
        else {
            return ToolOutput::error("missing required argument: patch");
        };
        match apply_patch(patch) {
            Ok(summary) => ToolOutput::ok(summary.join("\n")),
            Err(error) => ToolOutput::error(error),
        }
    }
}

/// Caminhos citados nos cabeçalhos do patch (usado pela política mesmo antes
/// da validação completa do corpo).
fn policy_paths(patch: &str) -> Vec<String> {
    const PREFIXES: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    let mut paths = Vec::new();
    for line in patch.lines() {
        let line = line.trim_end_matches('\r').trim();
        for prefix in PREFIXES {
            if let Some(rest) = line.strip_prefix(prefix) {
                let path = rest.trim();
                if !path.is_empty() {
                    paths.push(path.to_string());
                }
            }
        }
    }
    paths
}

fn parse_patch(patch: &str) -> Result<Vec<PatchOp>, String> {
    let lines: Vec<&str> = patch
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    let mut index = 0usize;
    while index < lines.len() && lines[index].trim().is_empty() {
        index += 1;
    }
    if index >= lines.len() || lines[index].trim() != "*** Begin Patch" {
        return Err("patch must start with `*** Begin Patch`".into());
    }
    index += 1;
    let mut ops = Vec::new();
    let mut ended = false;
    while index < lines.len() {
        let line = lines[index];
        if line.trim() == "*** End Patch" {
            ended = true;
            break;
        }
        if line.trim().is_empty() {
            index += 1;
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Add File: ") {
            let path = raw_path.trim().to_string();
            if path.is_empty() {
                return Err("Add File header is missing a path".into());
            }
            index += 1;
            let mut content_lines: Vec<&str> = Vec::new();
            while index < lines.len() && !lines[index].starts_with("*** ") {
                let body_line = lines[index];
                if let Some(rest) = body_line.strip_prefix('+') {
                    content_lines.push(rest);
                } else if body_line.is_empty() {
                    content_lines.push("");
                } else {
                    return Err(format!(
                        "Add File `{path}`: lines must start with `+` (got {body_line:?})"
                    ));
                }
                index += 1;
            }
            let content = if content_lines.is_empty() {
                String::new()
            } else {
                let mut joined = content_lines.join("\n");
                joined.push('\n');
                joined
            };
            ops.push(PatchOp::Add { path, content });
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Delete File: ") {
            let path = raw_path.trim().to_string();
            if path.is_empty() {
                return Err("Delete File header is missing a path".into());
            }
            ops.push(PatchOp::Delete { path });
            index += 1;
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Update File: ") {
            let path = raw_path.trim().to_string();
            if path.is_empty() {
                return Err("Update File header is missing a path".into());
            }
            index += 1;
            let mut move_to = None;
            if index < lines.len()
                && let Some(raw_dest) = lines[index].strip_prefix("*** Move to: ")
            {
                let dest = raw_dest.trim().to_string();
                if dest.is_empty() {
                    return Err("Move to header is missing a path".into());
                }
                move_to = Some(dest);
                index += 1;
            }
            let mut hunks: Vec<Hunk> = Vec::new();
            let mut current: Vec<HunkLine> = Vec::new();
            while index < lines.len() && !lines[index].starts_with("*** ") {
                let body_line = lines[index];
                index += 1;
                if body_line.starts_with("@@") {
                    if !current.is_empty() {
                        hunks.push(Hunk {
                            lines: std::mem::take(&mut current),
                        });
                    }
                    continue;
                }
                if let Some(rest) = body_line.strip_prefix(' ') {
                    current.push(HunkLine::Context(rest.to_string()));
                } else if let Some(rest) = body_line.strip_prefix('-') {
                    current.push(HunkLine::Remove(rest.to_string()));
                } else if let Some(rest) = body_line.strip_prefix('+') {
                    current.push(HunkLine::Add(rest.to_string()));
                } else if body_line.is_empty() {
                    current.push(HunkLine::Context(String::new()));
                } else {
                    return Err(format!(
                        "Update File `{path}`: invalid line {body_line:?} (must start with ' ', '+' or '-')"
                    ));
                }
            }
            if !current.is_empty() {
                hunks.push(Hunk { lines: current });
            }
            // Aceita `*** Move to:` também depois dos hunks.
            if index < lines.len()
                && move_to.is_none()
                && let Some(raw_dest) = lines[index].strip_prefix("*** Move to: ")
            {
                let dest = raw_dest.trim().to_string();
                if dest.is_empty() {
                    return Err("Move to header is missing a path".into());
                }
                move_to = Some(dest);
                index += 1;
            }
            if hunks.is_empty() && move_to.is_none() {
                return Err(format!("Update File `{path}` has no changes"));
            }
            ops.push(PatchOp::Update {
                path,
                move_to,
                hunks,
            });
            continue;
        }
        if line.starts_with("*** ") {
            return Err(format!("unknown patch header: {line}"));
        }
        return Err(format!("unexpected line outside a file section: {line:?}"));
    }
    if !ended {
        return Err("patch is missing `*** End Patch`".into());
    }
    if ops.is_empty() {
        return Err("patch contains no file operations".into());
    }
    Ok(ops)
}

fn apply_patch(patch: &str) -> Result<Vec<String>, String> {
    let ops = parse_patch(patch)?;
    let mut virtual_files: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    let mut summary = Vec::new();
    for op in ops {
        match op {
            PatchOp::Add { path, content } => {
                let resolved = resolve_home(&path);
                if read_current(&mut virtual_files, &resolved)?.is_some() {
                    return Err(format!("Add File `{path}`: file already exists"));
                }
                virtual_files.insert(resolved, Some(content));
                summary.push(format!("A {path}"));
            }
            PatchOp::Delete { path } => {
                let resolved = resolve_home(&path);
                if read_current(&mut virtual_files, &resolved)?.is_none() {
                    return Err(format!("Delete File `{path}`: file not found"));
                }
                virtual_files.insert(resolved, None);
                summary.push(format!("D {path}"));
            }
            PatchOp::Update {
                path,
                move_to,
                hunks,
            } => {
                let resolved = resolve_home(&path);
                let Some(current) = read_current(&mut virtual_files, &resolved)? else {
                    return Err(format!("Update File `{path}`: file not found"));
                };
                let updated = apply_hunks(&current, &hunks)?;
                if let Some(dest_raw) = move_to {
                    let dest = resolve_home(&dest_raw);
                    if dest != resolved {
                        if read_current(&mut virtual_files, &dest)?.is_some() {
                            return Err(format!(
                                "Move to `{dest_raw}`: destination already exists"
                            ));
                        }
                        virtual_files.insert(resolved, None);
                        virtual_files.insert(dest, Some(updated));
                        summary.push(format!("M {path} -> {dest_raw}"));
                    } else {
                        virtual_files.insert(resolved, Some(updated));
                        summary.push(format!("M {path}"));
                    }
                } else {
                    virtual_files.insert(resolved, Some(updated));
                    summary.push(format!("M {path}"));
                }
            }
        }
    }

    // Todos os arquivos foram validados; agora aplica escritas e remoções.
    let mut removals = Vec::new();
    for (path, state) in &virtual_files {
        match state {
            Some(content) => {
                atomic_write(path, content)
                    .map_err(|error| format!("write {} failed: {error}", path.display()))?;
            }
            None => removals.push(path.clone()),
        }
    }
    for path in removals {
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|error| format!("remove {} failed: {error}", path.display()))?;
        }
    }
    Ok(summary)
}

fn read_current(
    files: &mut BTreeMap<PathBuf, Option<String>>,
    path: &Path,
) -> Result<Option<String>, String> {
    if let Some(existing) = files.get(path) {
        return Ok(existing.clone());
    }
    let state = match std::fs::metadata(path) {
        Ok(metadata) => {
            if metadata.is_dir() {
                return Err(format!("{} is a directory", path.display()));
            }
            if metadata.len() > 4 * 1024 * 1024 {
                return Err(format!(
                    "{} is too large to patch ({} bytes)",
                    path.display(),
                    metadata.len()
                ));
            }
            Some(
                std::fs::read_to_string(path)
                    .map_err(|error| format!("cannot read {}: {error}", path.display()))?,
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("cannot access {}: {error}", path.display())),
    };
    files.insert(path.to_path_buf(), state.clone());
    Ok(state)
}

fn apply_hunks(content: &str, hunks: &[Hunk]) -> Result<String, String> {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut cursor = 0usize;
    for (hunk_index, hunk) in hunks.iter().enumerate() {
        let mut old_lines: Vec<&str> = Vec::new();
        let mut new_lines: Vec<&str> = Vec::new();
        for line in &hunk.lines {
            match line {
                HunkLine::Context(text) => {
                    old_lines.push(text);
                    new_lines.push(text);
                }
                HunkLine::Remove(text) => old_lines.push(text),
                HunkLine::Add(text) => new_lines.push(text),
            }
        }
        if old_lines.is_empty() {
            if cursor > lines.len() {
                return Err(format!(
                    "hunk {}: insertion past end of file",
                    hunk_index + 1
                ));
            }
            for (offset, line) in new_lines.iter().enumerate() {
                lines.insert(cursor + offset, (*line).to_string());
            }
            cursor += new_lines.len();
            continue;
        }
        let mut found = None;
        if cursor <= lines.len() && old_lines.len() <= lines.len() {
            for start in cursor..=(lines.len() - old_lines.len()) {
                if lines[start..start + old_lines.len()]
                    .iter()
                    .zip(old_lines.iter())
                    .all(|(actual, expected)| actual == expected)
                {
                    found = Some(start);
                    break;
                }
            }
        }
        let Some(start) = found else {
            return Err(format!(
                "hunk {}: context not found (expected {} line(s) starting with {:?})",
                hunk_index + 1,
                old_lines.len(),
                old_lines[0]
            ));
        };
        let replacement: Vec<String> = new_lines.iter().map(|line| (*line).to_string()).collect();
        lines.splice(start..start + old_lines.len(), replacement);
        cursor = start + new_lines.len();
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn patch_with(paths: &[(&str, &str)]) -> String {
        let mut out = String::from("*** Begin Patch\n");
        for (kind, rest) in paths {
            out.push_str("*** ");
            out.push_str(kind);
            out.push_str(": ");
            out.push_str(rest);
            out.push_str(paths_lines(kind));
        }
        out.push_str("*** End Patch\n");
        out
    }

    fn paths_lines(kind: &str) -> &'static str {
        match kind {
            "Add File" => "\n+one\n+two\n",
            "Update File" => "\n one\n-two\n+three\n",
            "Delete File" => "\n",
            _ => "",
        }
    }

    #[test]
    fn add_update_move_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("nested/b.txt");
        let c = dir.path().join("c.txt");
        let patch = format!(
            "*** Begin Patch\n\
             *** Add File: {a}\n+hello\n+world\n\
             *** Add File: {c}\n+temp\n\
             *** Update File: {a}\n@@\n hello\n-world\n+rust\n*** Move to: {b}\n\
             *** Delete File: {c}\n\
             *** End Patch\n",
            a = a.display(),
            b = b.display(),
            c = c.display()
        );
        let summary = apply_patch(&patch).unwrap();
        assert_eq!(summary.len(), 4);
        assert!(!a.exists());
        assert!(!c.exists());
        assert_eq!(fs::read_to_string(&b).unwrap(), "hello\nrust\n");
    }

    #[test]
    fn validation_failure_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let new_file = dir.path().join("new.txt");
        let missing = dir.path().join("missing.txt");
        let patch = format!(
            "*** Begin Patch\n\
             *** Add File: {new_file}\n+created\n\
             *** Update File: {missing}\n-old\n+new\n\
             *** End Patch\n",
            new_file = new_file.display(),
            missing = missing.display()
        );
        let error = apply_patch(&patch).unwrap_err();
        assert!(error.contains("not found"), "{error}");
        assert!(!new_file.exists());
    }

    #[test]
    fn rejects_malformed_patch_and_add_existing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(apply_patch("not a patch").is_err());
        let existing = dir.path().join("exists.txt");
        fs::write(&existing, "x\n").unwrap();
        let patch = format!(
            "*** Begin Patch\n*** Add File: {}\n+y\n*** End Patch\n",
            existing.display()
        );
        assert!(apply_patch(&patch).unwrap_err().contains("already exists"));
        assert_eq!(fs::read_to_string(&existing).unwrap(), "x\n");
    }

    #[test]
    fn policy_takes_worst_decision_across_paths() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("inside.txt");
        let outside = PathBuf::from("/etc/hostname");
        let policy = ToolPolicy::new(dir.path().to_path_buf(), "home", vec![], vec![]);
        let inside_patch = patch_with(&[("Add File", &inside.to_string_lossy())]);
        assert_eq!(
            PatchTool.decision(&json!({"patch": inside_patch}), &policy),
            Decision::Allow
        );
        let mixed = format!(
            "*** Begin Patch\n\
             *** Add File: {}\n+x\n\
             *** Add File: {}\n+y\n\
             *** End Patch\n",
            inside.display(),
            outside.display()
        );
        assert_eq!(
            PatchTool.decision(&json!({"patch": mixed}), &policy),
            Decision::Ask
        );
        let deny_policy = ToolPolicy::new(
            dir.path().to_path_buf(),
            "home",
            vec!["~/.ssh".into()],
            vec![],
        );
        let denied = format!(
            "*** Begin Patch\n*** Update File: {}/.ssh/config\n x\n*** End Patch\n",
            dir.path().display()
        );
        assert_eq!(
            PatchTool.decision(&json!({"patch": denied}), &deny_policy),
            Decision::Deny
        );
    }
}

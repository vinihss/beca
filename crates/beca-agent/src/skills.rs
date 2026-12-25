use std::fs;
use std::path::PathBuf;

use crate::paths::expand_home;

const MAX_SKILL_FILE_BYTES: u64 = 512 * 1024;

/// Skill/playbook carregado de `<dir>/<nome>/SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
    pub root: PathBuf,
}

/// Descobre skills em um ou mais diretórios configurados.
pub struct SkillStore {
    dirs: Vec<PathBuf>,
    max_file_bytes: u64,
}

impl SkillStore {
    pub fn from_config(cfg: &beca_core::config::AiSkillsConfig) -> Self {
        let dirs = cfg
            .dirs
            .iter()
            .map(|raw| raw.trim())
            .filter(|raw| !raw.is_empty())
            .map(expand_home)
            .collect();
        Self {
            dirs,
            max_file_bytes: MAX_SKILL_FILE_BYTES,
        }
    }

    pub fn with_dirs(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs,
            max_file_bytes: MAX_SKILL_FILE_BYTES,
        }
    }

    /// Lista skills válidas (primeiro diretório vence em caso de nome repetido).
    pub fn discover(&self) -> Vec<Skill> {
        let mut out: Vec<Skill> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for dir in &self.dirs {
            let Ok(canonical_root) = fs::canonicalize(dir) else {
                continue;
            };
            let Ok(entries) = fs::read_dir(&canonical_root) else {
                continue;
            };
            let mut items: Vec<_> = entries.flatten().collect();
            items.sort_by_key(|entry| entry.file_name());
            for entry in items {
                let entry_path = entry.path();
                let Ok(canonical_dir) = fs::canonicalize(&entry_path) else {
                    continue;
                };
                if !canonical_dir.starts_with(&canonical_root) || !canonical_dir.is_dir() {
                    continue;
                }
                let skill_path = canonical_dir.join("SKILL.md");
                let Ok(canonical_file) = fs::canonicalize(&skill_path) else {
                    continue;
                };
                if !canonical_file.starts_with(&canonical_root) {
                    continue;
                }
                let Ok(metadata) = fs::metadata(&canonical_file) else {
                    continue;
                };
                if !metadata.is_file() || metadata.len() > self.max_file_bytes {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&canonical_file) else {
                    continue;
                };
                let default_name = entry.file_name().to_string_lossy().into_owned();
                let (name, description, body) = parse_skill(&content, &default_name);
                if name.is_empty() || seen.iter().any(|n| n == &name) {
                    continue;
                }
                seen.push(name.clone());
                out.push(Skill {
                    name,
                    description,
                    body,
                    path: canonical_file,
                    root: canonical_root.clone(),
                });
            }
        }
        out
    }

    pub fn catalog(&self) -> Vec<(String, String)> {
        self.discover()
            .into_iter()
            .map(|skill| (skill.name, skill.description))
            .collect()
    }

    pub fn load(&self, name: &str) -> Result<Skill, String> {
        let name = name.trim();
        validate_skill_name(name)?;
        let skill = self
            .discover()
            .into_iter()
            .find(|skill| skill.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("skill not found: {name}"))?;
        // Revalida o caminho canônico contra o diretório raiz.
        let canonical_root = fs::canonicalize(&skill.root)
            .map_err(|error| format!("cannot resolve skill root: {error}"))?;
        let canonical_file = fs::canonicalize(&skill.path)
            .map_err(|error| format!("cannot resolve skill file: {error}"))?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err("skill path escapes configured directory".into());
        }
        let metadata = fs::metadata(&canonical_file)
            .map_err(|error| format!("cannot stat skill file: {error}"))?;
        if metadata.len() > self.max_file_bytes {
            return Err(format!(
                "skill file too large ({} bytes > {})",
                metadata.len(),
                self.max_file_bytes
            ));
        }
        Ok(skill)
    }
}

fn validate_skill_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("skill name must not be empty".into());
    }
    if name.len() > 128 {
        return Err("skill name is too long".into());
    }
    if name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.starts_with('.')
        || name.chars().any(|ch| ch.is_control())
    {
        return Err(format!("invalid skill name: {name}"));
    }
    Ok(())
}

fn parse_skill(content: &str, default_name: &str) -> (String, String, String) {
    let normalized = content.replace("\r\n", "\n");
    let mut name = String::new();
    let mut description = String::new();
    let mut body_lines: Vec<&str> = Vec::new();
    let mut in_frontmatter = false;
    let mut closed_frontmatter = false;
    let mut first_line = true;
    for line in normalized.lines() {
        if first_line {
            first_line = false;
            if line.trim() == "---" {
                in_frontmatter = true;
                continue;
            }
        }
        if in_frontmatter {
            if line.trim() == "---" {
                in_frontmatter = false;
                closed_frontmatter = true;
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                let key = key.trim().to_ascii_lowercase();
                let value = value
                    .trim()
                    .trim_matches(|ch| ch == '"' || ch == '\'')
                    .trim();
                match key.as_str() {
                    "name" if !value.is_empty() => name = value.to_string(),
                    "description" if !value.is_empty() => description = value.to_string(),
                    _ => {}
                }
            }
            continue;
        }
        body_lines.push(line);
    }
    let body = if in_frontmatter && !closed_frontmatter {
        // Frontmatter não fechado: trata tudo como conteúdo normal.
        normalized.trim().to_string()
    } else {
        body_lines.join("\n").trim().to_string()
    };
    if name.is_empty() {
        name = default_name.trim().to_string();
    }
    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .chars()
            .take(200)
            .collect();
    }
    (name, description, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &std::path::Path, dir: &str, content: &str) {
        let path = root.join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("SKILL.md"), content).unwrap();
    }

    #[test]
    fn discovers_and_loads_frontmatter_skills() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "deploy",
            "---\nname: deploy\ndescription: \"Publica o app\"\n---\n# Passos\n1. build\n",
        );
        write_skill(dir.path(), "plain", "# Título\nprimeira linha\n");
        let store = SkillStore::with_dirs(vec![dir.path().to_path_buf()]);
        let catalog = store.catalog();
        assert_eq!(catalog.len(), 2);
        assert!(
            catalog
                .iter()
                .any(|(n, d)| n == "deploy" && d == "Publica o app")
        );
        assert!(catalog.iter().any(|(n, _)| n == "plain"));

        let skill = store.load("deploy").unwrap();
        assert_eq!(skill.body, "# Passos\n1. build");
    }

    #[test]
    fn rejects_traversal_and_missing_skills() {
        let dir = tempfile::tempdir().unwrap();
        write_skill(
            dir.path(),
            "deploy",
            "---\nname: deploy\ndescription: d\n---\ncorpo",
        );
        let store = SkillStore::with_dirs(vec![dir.path().to_path_buf()]);
        assert!(store.load("../deploy").is_err());
        assert!(store.load("deploy/../x").is_err());
        assert!(store.load("/etc/passwd").is_err());
        assert!(store.load("missing").is_err());
    }
}

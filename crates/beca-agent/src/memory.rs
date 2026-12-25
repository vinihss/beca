use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::paths::{ai_state_dir, expand_home};

/// Entrada da memória persistente do assistente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: u64,
    pub content: String,
    #[serde(default)]
    pub created_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MemoryFile {
    #[serde(default)]
    entries: Vec<MemoryEntry>,
}

pub fn resolve_memory_path(cfg: &beca_core::config::AiMemoryConfig) -> PathBuf {
    let raw = cfg.file.trim();
    if raw.is_empty() {
        ai_state_dir().join("memory.json")
    } else {
        expand_home(raw)
    }
}

/// Armazenamento JSON da memória (`$XDG_STATE_HOME/beca/ai/memory.json`).
pub struct MemoryStore {
    path: PathBuf,
    max_entries: usize,
    inject_max: usize,
    lock: Mutex<()>,
}

impl MemoryStore {
    pub fn from_config(cfg: &beca_core::config::AiMemoryConfig) -> Self {
        Self::with_path(resolve_memory_path(cfg), cfg.max_entries, cfg.inject_max)
    }

    pub fn with_path(path: PathBuf, max_entries: usize, inject_max: usize) -> Self {
        let max_entries = max_entries.clamp(1, 100_000);
        let inject_max = inject_max.min(max_entries);
        Self {
            path,
            max_entries,
            inject_max,
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_unlocked(&self) -> Result<Vec<MemoryEntry>, String> {
        match fs::read_to_string(&self.path) {
            Ok(raw) => {
                if raw.trim().is_empty() {
                    return Ok(Vec::new());
                }
                let file: MemoryFile = serde_json::from_str(&raw).map_err(|error| {
                    format!("invalid memory file {}: {error}", self.path.display())
                })?;
                Ok(file.entries)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(format!("cannot read {}: {error}", self.path.display())),
        }
    }

    fn save_unlocked(&self, entries: &[MemoryEntry]) -> Result<(), String> {
        let file = MemoryFile {
            entries: entries.to_vec(),
        };
        let mut json = serde_json::to_string_pretty(&file)
            .map_err(|error| format!("serialize memory failed: {error}"))?;
        json.push('\n');
        atomic_write(&self.path, &json).map_err(|error| format!("write memory failed: {error}"))
    }

    pub fn add(&self, content: &str) -> Result<String, String> {
        let content = content.split_whitespace().collect::<Vec<_>>().join(" ");
        if content.is_empty() {
            return Err("memory content must not be empty".into());
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.load_unlocked()?;
        if let Some(existing) = entries
            .iter()
            .find(|entry| entry.content.eq_ignore_ascii_case(&content))
        {
            return Ok(format!("memory already exists (#{})", existing.id));
        }
        let next_id = entries.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
        entries.push(MemoryEntry {
            id: next_id,
            content,
            created_at: now_secs(),
        });
        if entries.len() > self.max_entries {
            let excess = entries.len() - self.max_entries;
            entries.drain(0..excess);
        }
        self.save_unlocked(&entries)?;
        Ok(format!("saved memory #{next_id}"))
    }

    pub fn remove(&self, id: u64) -> Result<String, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = self.load_unlocked()?;
        let before = entries.len();
        entries.retain(|entry| entry.id != id);
        if entries.len() == before {
            return Err(format!("memory #{id} not found"));
        }
        self.save_unlocked(&entries)?;
        Ok(format!("removed memory #{id}"))
    }

    /// Busca case-insensitive por substring; mais recentes primeiro.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MemoryEntry>, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_unlocked()?;
        let needle = query.trim().to_lowercase();
        let mut found: Vec<MemoryEntry> = entries
            .into_iter()
            .rev()
            .filter(|entry| needle.is_empty() || entry.content.to_lowercase().contains(&needle))
            .take(limit.clamp(1, 200))
            .collect();
        found.shrink_to_fit();
        Ok(found)
    }

    /// Lista as entradas mais recentes primeiro.
    pub fn list(&self, limit: usize) -> Result<Vec<MemoryEntry>, String> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_unlocked()?;
        Ok(entries
            .into_iter()
            .rev()
            .take(limit.clamp(1, 10_000))
            .collect())
    }

    /// Entradas mais recentes (ordem cronológica) para injeção no prompt.
    pub fn recent(&self) -> Result<Vec<MemoryEntry>, String> {
        if self.inject_max == 0 {
            return Ok(Vec::new());
        }
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.load_unlocked()?;
        let start = entries.len().saturating_sub(self.inject_max);
        Ok(entries[start..].to_vec())
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn atomic_write(path: &Path, content: &str) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "memory".into());
    let tmp = path.with_file_name(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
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

    #[test]
    fn add_search_list_remove_and_dedup() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::with_path(dir.path().join("memory.json"), 3, 2);
        assert!(store.add("  gosta de   Rust  ").unwrap().contains("saved"));
        assert!(
            store
                .add("gosta de Rust")
                .unwrap()
                .contains("already exists")
        );
        store.add("usa Hyprland").unwrap();
        store.add("prefere respostas curtas").unwrap();
        store.add("quarta entrada").unwrap();
        // limite de 3 removeu a entrada mais antiga ("Rust")
        let all = store.list(10).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|e| !e.content.contains("Rust")));
        assert!(all.iter().any(|e| e.content == "usa Hyprland"));

        let found = store.search("hypr", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].content, "usa Hyprland");

        let recent = store.recent().unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[1].content, "quarta entrada");

        let id = found[0].id;
        assert!(store.remove(id).unwrap().contains("removed"));
        assert!(store.remove(id).is_err());
    }

    #[test]
    fn corrupt_file_reports_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        fs::write(&path, "{ not json").unwrap();
        let store = MemoryStore::with_path(path, 10, 5);
        assert!(store.list(10).is_err());
        assert!(store.add("x").is_err());
    }
}

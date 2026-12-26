//! Estado mínimo de sessão no beca (`gateway_session.json`).
//!
//! Não é log de conversa: guarda apenas o `session_id` do gateway para que voz
//! e chat reutilizem a mesma sessão entre reinícios do residente `ai:serve`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewaySession {
    pub session_id: String,
    pub title: String,
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })
        .unwrap_or_else(|| PathBuf::from(".local/state"));
    base.join("beca").join("ai").join("gateway_session.json")
}

pub struct GatewaySessionStore {
    path: PathBuf,
}

impl GatewaySessionStore {
    pub fn new() -> Self {
        Self {
            path: default_path(),
        }
    }

    pub fn with_dir(dir: impl AsRef<Path>) -> Self {
        Self {
            path: dir.as_ref().join("gateway_session.json"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Option<GatewaySession>> {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return Ok(None);
        };
        let session: GatewaySession = serde_json::from_slice(&bytes)
            .with_context(|| format!("decode {}", self.path.display()))?;
        if session.session_id.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(session))
    }

    pub fn save(&self, session: &GatewaySession) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let bytes = serde_json::to_vec_pretty(session)?;
        std::fs::write(&self.path, bytes).with_context(|| format!("write {}", self.path.display()))
    }

    pub fn clear(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("remove {}", self.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_load_and_clear_round_trip() {
        let dir = std::env::temp_dir().join(format!("beca-gateway-session-{}", std::process::id()));
        let store = GatewaySessionStore::with_dir(&dir);
        assert_eq!(store.load().unwrap(), None);
        let session = GatewaySession {
            session_id: "ses_123".into(),
            title: "Beca".into(),
        };
        store.save(&session).unwrap();
        assert_eq!(store.load().unwrap(), Some(session));
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_empty_session_id() {
        let dir = std::env::temp_dir().join(format!("beca-gateway-empty-{}", std::process::id()));
        let store = GatewaySessionStore::with_dir(&dir);
        store
            .save(&GatewaySession {
                session_id: String::new(),
                title: "Beca".into(),
            })
            .unwrap();
        assert_eq!(store.load().unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

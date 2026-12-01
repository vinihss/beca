use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum AiRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiMessage {
    pub role: AiRole,
    pub content: String,
    #[serde(default)]
    pub streaming: bool,
    #[serde(default)]
    pub created_at: String,
}

impl AiMessage {
    pub fn user(content: String) -> Self {
        Self {
            role: AiRole::User,
            content,
            streaming: false,
            created_at: timestamp(),
        }
    }

    pub fn assistant(content: String, streaming: bool) -> Self {
        Self {
            role: AiRole::Assistant,
            content,
            streaming,
            created_at: timestamp(),
        }
    }

    pub fn to_api_value(&self) -> serde_json::Value {
        serde_json::json!({
            "role": match self.role {
                AiRole::User => "user",
                AiRole::Assistant => "assistant",
            },
            "content": self.content,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiSession {
    pub id: String,
    pub created_at: String,
    #[serde(default)]
    pub messages: Vec<AiMessage>,
}

impl AiSession {
    pub fn new() -> Self {
        Self {
            id: new_session_id(),
            created_at: timestamp(),
            messages: Vec::new(),
        }
    }

    pub fn push(&mut self, message: AiMessage, max_messages: usize) {
        self.messages.push(message);
        trim(&mut self.messages, max_messages);
    }

    pub fn update_streaming_assistant(&mut self, content: String) {
        if let Some(message) = self
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.role == AiRole::Assistant && m.streaming)
        {
            message.content = content;
        } else {
            self.messages.push(AiMessage::assistant(content, true));
        }
    }

    pub fn finish_streaming(&mut self, content: String, max_messages: usize) {
        if let Some(message) = self
            .messages
            .iter_mut()
            .rev()
            .find(|m| m.role == AiRole::Assistant && m.streaming)
        {
            message.content = content;
            message.streaming = false;
            message.created_at = timestamp();
        } else {
            self.messages.push(AiMessage::assistant(content, false));
        }
        trim(&mut self.messages, max_messages);
    }

    pub fn cancel_streaming(&mut self, max_messages: usize) {
        if let Some(pos) = self
            .messages
            .iter()
            .rposition(|m| m.role == AiRole::Assistant && m.streaming)
        {
            if self.messages[pos].content.trim().is_empty() {
                self.messages.remove(pos);
            } else {
                self.messages[pos].streaming = false;
                self.messages[pos].created_at = timestamp();
            }
        }
        trim(&mut self.messages, max_messages);
    }

    pub fn api_messages(&self, system_prompt: &str, max_messages: usize) -> Vec<serde_json::Value> {
        let mut messages = Vec::new();
        if !system_prompt.trim().is_empty() {
            messages.push(serde_json::json!({
                "role": "system",
                "content": system_prompt,
            }));
        }
        let start = self.messages.len().saturating_sub(max_messages);
        for message in &self.messages[start..] {
            if !message.streaming && !message.content.trim().is_empty() {
                messages.push(message.to_api_value());
            }
        }
        messages
    }
}

impl Default for AiSession {
    fn default() -> Self {
        Self::new()
    }
}

fn trim(messages: &mut Vec<AiMessage>, max_messages: usize) {
    if max_messages == 0 {
        messages.clear();
        return;
    }
    if messages.len() > max_messages {
        let excess = messages.len() - max_messages;
        messages.drain(0..excess);
    }
}

pub struct AiStorage {
    dir: PathBuf,
}

impl Default for AiStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl AiStorage {
    pub fn new() -> Self {
        Self {
            dir: ai_state_dir(),
        }
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn session_path(&self) -> PathBuf {
        self.dir.join("session.json")
    }

    pub fn archive_dir(&self) -> PathBuf {
        self.dir.join("sessions")
    }

    pub fn load(&self) -> Result<AiSession> {
        let path = self.session_path();
        if !path.exists() {
            return Ok(AiSession::new());
        }
        let bytes =
            fs::read(&path).with_context(|| format!("read AI session {}", path.display()))?;
        match serde_json::from_slice::<AiSession>(&bytes) {
            Ok(session) => Ok(session),
            Err(error) => {
                let backup = path
                    .with_extension(format!("corrupt-{}", timestamp().replace([':', ' '], "-")));
                let _ = fs::rename(&path, &backup);
                Err(anyhow::anyhow!(
                    "invalid AI session (backed up to {}): {error}",
                    backup.display()
                ))
            }
        }
    }

    pub fn load_or_new(&self) -> AiSession {
        match self.load() {
            Ok(session) => session,
            Err(error) => {
                eprintln!("[ai] {error:#}");
                AiSession::new()
            }
        }
    }

    pub fn save(&self, session: &AiSession) -> Result<()> {
        fs::create_dir_all(&self.dir)
            .with_context(|| format!("create AI state dir {}", self.dir.display()))?;
        atomic_write(&self.session_path(), session)
    }

    pub fn archive(&self, session: &AiSession) -> Result<PathBuf> {
        let dir = self.archive_dir();
        fs::create_dir_all(&dir)
            .with_context(|| format!("create AI archive dir {}", dir.display()))?;
        let path = dir.join(format!("{}.json", safe_session_id(&session.id)));
        atomic_write(&path, session)?;
        Ok(path)
    }
}

fn atomic_write<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).context("serialize AI session")?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("write {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))?;
    Ok(())
}

fn safe_session_id(id: &str) -> String {
    let filtered: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if filtered.is_empty() {
        "session".to_string()
    } else {
        filtered
    }
}

pub fn ai_state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })
        .unwrap_or_else(|| PathBuf::from(".local").join("state"))
        .join("beca")
        .join("ai")
}

fn new_session_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("ai-{nanos}")
}

fn timestamp() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage(dir: &Path) -> AiStorage {
        AiStorage::with_dir(dir.to_path_buf())
    }

    #[test]
    fn session_trims_old_messages() {
        let mut session = AiSession::new();
        for i in 0..6 {
            session.push(AiMessage::user(format!("m{i}")), 4);
        }
        assert_eq!(session.messages.len(), 4);
        assert_eq!(session.messages[0].content, "m2");
    }

    #[test]
    fn streaming_assistant_is_updated_in_place() {
        let mut session = AiSession::new();
        session.push(AiMessage::user("pergunta".into()), 10);
        session.update_streaming_assistant("resp".into());
        session.update_streaming_assistant("resposta".into());
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[1].content, "resposta");
        session.finish_streaming("resposta final".into(), 10);
        assert!(!session.messages[1].streaming);
        assert_eq!(session.messages[1].content, "resposta final");
    }

    #[test]
    fn save_load_and_archive_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let store = storage(root.path());
        let mut session = AiSession::new();
        session.push(AiMessage::user("oi".into()), 10);
        store.save(&session).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, session);
        let archive = store.archive(&loaded).unwrap();
        assert!(archive.exists());
    }

    #[test]
    fn api_messages_ignore_streaming_placeholder() {
        let mut session = AiSession::new();
        session.push(AiMessage::user("pergunta".into()), 10);
        session.update_streaming_assistant("...".into());
        let messages = session.api_messages("system", 10);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "pergunta");
    }
}

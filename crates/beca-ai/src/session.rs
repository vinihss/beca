use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use beca_agent::{Message as AgentMessage, ToolCall};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiRole {
    User,
    Assistant,
    Tool,
}

impl serde::Serialize for AiRole {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            AiRole::User => "user",
            AiRole::Assistant => "assistant",
            AiRole::Tool => "tool",
        })
    }
}

impl<'de> Deserialize<'de> for AiRole {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Sessões antigas gravavam `{"role":{"role":"user"}}` (enum
        // internamente etiquetado); aceita também o formato plano `"user"`.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Plain(String),
            Tagged { role: String },
        }
        let name = match Repr::deserialize(deserializer)? {
            Repr::Plain(name) | Repr::Tagged { role: name } => name,
        };
        match name.as_str() {
            "user" => Ok(AiRole::User),
            "assistant" => Ok(AiRole::Assistant),
            "tool" => Ok(AiRole::Tool),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["user", "assistant", "tool"],
            )),
        }
    }
}

/// Origem da mensagem do usuário (apenas exibição/filtro; não altera o payload
/// OpenAI-compatible enviado ao modelo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageOrigin {
    #[default]
    Text,
    Voice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiMessage {
    pub role: AiRole,
    pub content: String,
    #[serde(default)]
    pub streaming: bool,
    #[serde(default)]
    pub created_at: String,
    /// Chamadas de ferramenta pedidas pelo assistente (`role: assistant`).
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// Id da chamada respondida por uma mensagem `role: tool`.
    #[serde(default)]
    pub tool_call_id: String,
    /// Nome da ferramenta (só exibição; não vai para o payload da API).
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub is_error: bool,
    /// Origem da entrada (`text` ou `voice`); ausente em sessões legadas.
    #[serde(default)]
    pub origin: MessageOrigin,
}

impl AiMessage {
    pub fn user(content: String) -> Self {
        Self::user_with_origin(content, MessageOrigin::Text)
    }

    pub fn user_with_origin(content: String, origin: MessageOrigin) -> Self {
        Self {
            role: AiRole::User,
            content,
            streaming: false,
            created_at: timestamp(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
            tool_name: String::new(),
            is_error: false,
            origin,
        }
    }

    pub fn assistant(content: String, streaming: bool) -> Self {
        Self {
            role: AiRole::Assistant,
            content,
            streaming,
            created_at: timestamp(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
            tool_name: String::new(),
            is_error: false,
            origin: MessageOrigin::Text,
        }
    }

    pub fn tool(tool_call_id: String, tool_name: String, content: String, is_error: bool) -> Self {
        Self {
            role: AiRole::Tool,
            content,
            streaming: false,
            created_at: timestamp(),
            tool_calls: Vec::new(),
            tool_call_id,
            tool_name,
            is_error,
            origin: MessageOrigin::Text,
        }
    }

    /// Converte para o formato do harness (`beca-agent`). Mensagens
    /// apenas de exibição (tool sem `tool_call_id`) retornam `None`.
    pub fn to_agent_message(&self) -> Option<AgentMessage> {
        match self.role {
            AiRole::User => Some(AgentMessage::user(self.content.clone())),
            AiRole::Assistant => {
                if self.tool_calls.is_empty() {
                    Some(AgentMessage::assistant(self.content.clone()))
                } else {
                    Some(AgentMessage::Assistant {
                        content: self.content.clone(),
                        tool_calls: self.tool_calls.clone(),
                    })
                }
            }
            AiRole::Tool => {
                if self.tool_call_id.is_empty() {
                    None
                } else {
                    Some(AgentMessage::Tool {
                        tool_call_id: self.tool_call_id.clone(),
                        content: self.content.clone(),
                        is_error: self.is_error,
                    })
                }
            }
        }
    }

    pub fn to_api_value(&self) -> serde_json::Value {
        match self.to_agent_message() {
            Some(message) => message.to_api_value(),
            None => serde_json::json!({
                "role": match self.role {
                    AiRole::User => "user",
                    AiRole::Assistant => "assistant",
                    AiRole::Tool => "tool",
                },
                "content": self.content,
            }),
        }
    }

    /// Converte o histórico do harness em mensagens persistidas/expostas na UI.
    /// `System` é omitido (fica só no payload); o nome da ferramenta é
    /// recuperado do `assistant.tool_calls` correspondente.
    pub fn from_agent_messages(messages: &[AgentMessage], max_messages: usize) -> Vec<AiMessage> {
        let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut out = Vec::new();
        for message in messages {
            match message {
                AgentMessage::System { .. } => {}
                AgentMessage::User { content } => {
                    out.push(AiMessage::user(content.clone()));
                }
                AgentMessage::Assistant {
                    content,
                    tool_calls,
                } => {
                    for call in tool_calls {
                        names.insert(call.id.clone(), call.name.clone());
                    }
                    let mut converted = AiMessage::assistant(content.clone(), false);
                    converted.tool_calls = tool_calls.clone();
                    out.push(converted);
                }
                AgentMessage::Tool {
                    tool_call_id,
                    content,
                    is_error,
                } => {
                    let name = names.get(tool_call_id).cloned().unwrap_or_default();
                    out.push(AiMessage::tool(
                        tool_call_id.clone(),
                        name,
                        content.clone(),
                        *is_error,
                    ));
                }
            }
        }
        trim(&mut out, max_messages);
        out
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

    /// Encerra o streaming do assistente atual (mantém o texto parcial se
    /// houver; remove a bolha vazia).
    pub fn end_streaming_assistant(&mut self) {
        let Some(pos) = self
            .messages
            .iter()
            .rposition(|m| m.role == AiRole::Assistant && m.streaming)
        else {
            return;
        };
        if self.messages[pos].content.trim().is_empty() && self.messages[pos].tool_calls.is_empty()
        {
            self.messages.remove(pos);
        } else {
            self.messages[pos].streaming = false;
            self.messages[pos].created_at = timestamp();
        }
    }

    /// Substitui o histórico pelo resultado consolidado do agente, preservando
    /// a origem (`Text`/`Voice`) das mensagens do usuário já existentes.
    pub fn replace_from_agent_messages(&mut self, messages: &[AgentMessage], max_messages: usize) {
        let origins: Vec<(String, MessageOrigin)> = self
            .messages
            .iter()
            .filter(|message| message.role == AiRole::User)
            .map(|message| (message.content.clone(), message.origin))
            .collect();
        let mut converted = AiMessage::from_agent_messages(messages, max_messages);
        for message in &mut converted {
            if message.role == AiRole::User
                && let Some((_, origin)) = origins
                    .iter()
                    .rev()
                    .find(|(content, _)| content == &message.content)
            {
                message.origin = *origin;
            }
        }
        // Nunca deixe o histórico começar em `role: tool` (payload inválido)
        // nem terminar em `assistant.tool_calls` sem respostas.
        while matches!(converted.first(), Some(m) if m.role == AiRole::Tool) {
            converted.remove(0);
        }
        while let Some(last_assistant) = converted
            .iter()
            .rposition(|m| m.role == AiRole::Assistant && !m.tool_calls.is_empty())
        {
            let expected: Vec<String> = converted[last_assistant]
                .tool_calls
                .iter()
                .map(|call| call.id.clone())
                .collect();
            let answered: Vec<String> = converted[last_assistant + 1..]
                .iter()
                .filter(|m| m.role == AiRole::Tool)
                .map(|m| m.tool_call_id.clone())
                .collect();
            if expected.iter().all(|id| answered.contains(id)) {
                break;
            }
            converted.truncate(last_assistant);
        }
        self.messages = converted;
    }

    pub fn api_messages(&self, system_prompt: &str, max_messages: usize) -> Vec<AgentMessage> {
        let mut messages = Vec::new();
        if !system_prompt.trim().is_empty() {
            messages.push(AgentMessage::system(system_prompt));
        }
        let mut start = self.messages.len().saturating_sub(max_messages);
        while start < self.messages.len() && self.messages[start].role == AiRole::Tool {
            start += 1;
        }
        for message in &self.messages[start..] {
            if message.streaming {
                continue;
            }
            match message.role {
                AiRole::User if message.content.trim().is_empty() => continue,
                AiRole::Assistant
                    if message.content.trim().is_empty() && message.tool_calls.is_empty() =>
                {
                    continue;
                }
                _ => {}
            }
            if let Some(agent) = message.to_agent_message() {
                messages.push(agent);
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
    while matches!(messages.first(), Some(message) if message.role == AiRole::Tool) {
        messages.remove(0);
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
        let api: Vec<_> = messages.iter().map(|m| m.to_api_value()).collect();
        assert_eq!(api.len(), 2);
        assert_eq!(api[0]["role"], "system");
        assert_eq!(api[1]["content"], "pergunta");
    }

    #[test]
    fn tool_round_trip_through_agent_messages() {
        let call = ToolCall {
            id: "call-1".into(),
            name: "fs_read".into(),
            arguments: r#"{"path":"a.txt"}"#.into(),
        };
        let agent_messages = vec![
            AgentMessage::system("sys"),
            AgentMessage::user("leia a.txt"),
            AgentMessage::Assistant {
                content: String::new(),
                tool_calls: vec![call.clone()],
            },
            AgentMessage::tool("call-1", beca_agent::ToolOutput::ok("conteúdo")),
            AgentMessage::assistant("pronto"),
        ];
        let mut session = AiSession::new();
        session.replace_from_agent_messages(&agent_messages, 40);
        assert_eq!(session.messages.len(), 4);
        assert_eq!(session.messages[1].tool_calls[0].name, "fs_read");
        assert_eq!(session.messages[2].tool_name, "fs_read");
        assert_eq!(session.messages[2].tool_call_id, "call-1");
        let api: Vec<_> = session
            .api_messages("sys", 40)
            .iter()
            .map(|m| m.to_api_value())
            .collect();
        assert_eq!(api[2]["tool_calls"][0]["function"]["name"], "fs_read");
        assert_eq!(api[3]["role"], "tool");
        assert_eq!(api[3]["tool_call_id"], "call-1");
    }

    #[test]
    fn loads_legacy_nested_role_sessions() {
        let json = r#"{"id":"ai-1","created_at":"2026-01-01T00:00:00-03:00","messages":[
            {"role":{"role":"user"},"content":"oi","streaming":false,"created_at":"2026-01-01T00:00:01-03:00"},
            {"role":{"role":"assistant"},"content":"olá","streaming":false,"created_at":"2026-01-01T00:00:02-03:00"}
        ]}"#;
        let session: AiSession = serde_json::from_str(json).unwrap();
        assert_eq!(session.messages.len(), 2);
        assert_eq!(session.messages[0].role, AiRole::User);
        assert_eq!(session.messages[1].role, AiRole::Assistant);
        let saved = serde_json::to_string(&session).unwrap();
        assert!(saved.contains(r#""role":"user""#));
    }

    #[test]
    fn voice_origin_defaults_to_text_on_legacy_sessions_and_survives_replace() {
        let legacy = r#"{"id":"ai-1","created_at":"2026-01-01T00:00:00-03:00","messages":[
            {"role":"user","content":"oi","streaming":false,"created_at":"2026-01-01T00:00:01-03:00"}
        ]}"#;
        let session: AiSession = serde_json::from_str(legacy).unwrap();
        assert_eq!(session.messages[0].origin, MessageOrigin::Text);
        assert_eq!(
            session.messages[0].to_api_value(),
            serde_json::json!({"role": "user", "content": "oi"})
        );

        let mut session = AiSession::new();
        session.push(
            AiMessage::user_with_origin("qual a capital do Brasil?".into(), MessageOrigin::Voice),
            10,
        );
        let api = session.api_messages("sys", 10);
        assert_eq!(api.len(), 2);
        assert_eq!(api[1].to_api_value()["role"], "user");
        assert!(api[1].to_api_value().get("origin").is_none());

        session.replace_from_agent_messages(
            &[
                AgentMessage::user("qual a capital do Brasil?"),
                AgentMessage::assistant("Brasília."),
            ],
            10,
        );
        assert_eq!(session.messages[0].origin, MessageOrigin::Voice);

        let root = tempfile::tempdir().unwrap();
        let store = storage(root.path());
        store.save(&session).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded, session);
        let json = fs::read_to_string(store.session_path()).unwrap();
        assert!(json.contains(r#""origin": "voice""#));
    }

    #[test]
    fn drops_unanswered_trailing_tool_call() {
        let call = ToolCall {
            id: "call-1".into(),
            name: "shell".into(),
            arguments: "{}".into(),
        };
        let agent_messages = vec![
            AgentMessage::user("x"),
            AgentMessage::Assistant {
                content: String::new(),
                tool_calls: vec![call],
            },
        ];
        let mut session = AiSession::new();
        session.replace_from_agent_messages(&agent_messages, 40);
        assert_eq!(session.messages.len(), 1);
        assert_eq!(session.messages[0].role, AiRole::User);
    }
}

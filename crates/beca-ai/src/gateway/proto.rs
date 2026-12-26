//! Envelope e payloads do protocolo WebSocket do `office-gateway`.
//!
//! Referência: `services/gateway/internal/chat/proto/message.go` e
//! `services/telegram-go/internal/gateway/protocol.go` (repo `office-agent`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_PATH: &str = "/ws";
pub const TYPE_AUTH: &str = "auth";
pub const TYPE_AUTH_OK: &str = "auth.ok";
pub const TYPE_AUTH_ERROR: &str = "auth.error";
pub const TYPE_SESSION_CREATE: &str = "session.create";
pub const TYPE_SESSION_CREATED: &str = "session.created";
pub const TYPE_SESSION_ERROR: &str = "session.error";
pub const TYPE_SESSION_DESTROY: &str = "session.destroy";
pub const TYPE_SESSION_LIST: &str = "session.list";
pub const TYPE_SESSION_LIST_RESULT: &str = "session.list.result";
pub const TYPE_MESSAGE_SEND: &str = "message.send";
pub const TYPE_MESSAGE_SENT: &str = "message.sent";
pub const TYPE_FAST_REPLY: &str = "message.fast_reply";
pub const TYPE_PERMISSION_ASKED: &str = "permission.asked";
pub const TYPE_PERMISSION_RESPOND: &str = "permission.respond";
pub const TYPE_PERMISSION_RESPONDED: &str = "permission.responded";
pub const TYPE_EVENT: &str = "event";
pub const TYPE_PING: &str = "ping";
pub const TYPE_PONG: &str = "pong";
pub const TYPE_ERROR: &str = "error";

pub const EVENT_TEXT_DELTA: &str = "session.text.delta";
pub const EVENT_TEXT_ENDED: &str = "session.text.ended";
pub const EVENT_ERROR: &str = "session.error";

/// Eventos que encerram um turno (nunca devem ser descartados como "novos").
pub const TERMINAL_EVENTS: &[&str] = &[
    "session.idle",
    "session.error",
    "session.deleted",
    "session.execution.succeeded",
    "session.execution.failed",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

impl Envelope {
    /// Todo request client→gateway exige `id` não vazio (`proto.ValidateMessage`).
    pub fn request<T: Serialize>(kind: &str, id: String, payload: T) -> Result<Self, String> {
        Ok(Self {
            kind: kind.to_string(),
            id: Some(id),
            payload: Some(serde_json::to_value(payload).map_err(|e| e.to_string())?),
            trace_id: None,
        })
    }

    pub fn payload_value(&self) -> Value {
        self.payload.clone().unwrap_or(Value::Null)
    }

    /// Converte envelopes assíncronos do gateway em notificações tipadas.
    /// `permission.asked` pode vir como `type` próprio ou embutido em `event`.
    pub fn into_notification(self) -> Option<GatewayNotification> {
        match self.kind.as_str() {
            TYPE_EVENT => {
                let payload: EventPayload = serde_json::from_value(self.payload_value()).ok()?;
                if payload.event == TYPE_PERMISSION_ASKED {
                    let mut value = payload.data.clone();
                    if let Some(object) = value.as_object_mut() {
                        object
                            .entry("session_id".to_string())
                            .or_insert_with(|| Value::String(payload.session_id.clone()));
                    }
                    if let Ok(asked) = serde_json::from_value::<PermissionAskedPayload>(value) {
                        return Some(GatewayNotification::PermissionAsked(asked));
                    }
                }
                Some(GatewayNotification::Event {
                    session_id: payload.session_id,
                    event: payload.event,
                    data: payload.data,
                })
            }
            TYPE_PERMISSION_ASKED => {
                let asked: PermissionAskedPayload =
                    serde_json::from_value(self.payload_value()).ok()?;
                Some(GatewayNotification::PermissionAsked(asked))
            }
            TYPE_ERROR => {
                let err: ErrorPayload = serde_json::from_value(self.payload_value()).ok()?;
                Some(GatewayNotification::Error {
                    code: err.code,
                    message: err.message,
                })
            }
            _ => None,
        }
    }
}

/// Notificação assíncrona entregue pelo reader do gateway.
#[derive(Debug, Clone, PartialEq)]
pub enum GatewayNotification {
    Event {
        session_id: String,
        event: String,
        data: Value,
    },
    PermissionAsked(PermissionAskedPayload),
    Error {
        code: String,
        message: String,
    },
}

impl GatewayNotification {
    pub fn is_terminal(&self) -> bool {
        matches!(self, GatewayNotification::Event { event, .. } if TERMINAL_EVENTS.contains(&event.as_str()))
    }
}

/// Resposta aceita por `permission.respond` (enum `Permission.Reply` do opencode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionReply {
    Once,
    Always,
    Reject,
}

impl PermissionReply {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Always => "always",
            Self::Reject => "reject",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthPayload {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthOkPayload {
    pub client_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthErrorPayload {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRef {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionCreatePayload {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionCreatedPayload {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionErrorPayload {
    #[serde(default)]
    pub session_id: Option<String>,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDestroyPayload {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionListPayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub client_id: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListResultPayload {
    #[serde(default)]
    pub sessions: Vec<SessionInfo>,
    #[serde(default)]
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessagePart {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageSendPayload {
    pub session_id: String,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    pub parts: Vec<MessagePart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageSentPayload {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FastReplyPayload {
    pub session_id: String,
    #[serde(default)]
    pub intent: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAskedPayload {
    pub session_id: String,
    pub request_id: String,
    pub tool: String,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRespondPayload {
    pub session_id: String,
    pub request_id: String,
    pub response: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRespondedPayload {
    pub request_id: String,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventPayload {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub event: String,
    #[serde(default)]
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn client_request_envelope_has_non_empty_id() {
        let env =
            Envelope::request(TYPE_AUTH, "r1".into(), AuthPayload { token: "t".into() }).unwrap();
        assert_eq!(
            serde_json::to_value(&env).unwrap(),
            json!({"type": "auth", "id": "r1", "payload": {"token": "t"}})
        );
    }

    #[test]
    fn model_ref_uses_gateway_casing() {
        let model = ModelRef {
            provider_id: "openrouter".into(),
            model_id: "anthropic/claude".into(),
        };
        assert_eq!(
            serde_json::to_value(&model).unwrap(),
            json!({"providerID": "openrouter", "modelID": "anthropic/claude"})
        );
    }

    #[test]
    fn parses_permission_asked_in_both_wire_forms() {
        let direct = Envelope {
            kind: TYPE_PERMISSION_ASKED.into(),
            id: None,
            payload: Some(
                json!({"session_id":"s1","request_id":"p1","tool":"shell","prompt":"ok?"}),
            ),
            trace_id: None,
        };
        let nested = Envelope {
            kind: TYPE_EVENT.into(),
            id: None,
            payload: Some(json!({
                "sessionID": "s1",
                "event": "permission.asked",
                "data": {"request_id": "p1", "tool": "shell", "prompt": "ok?"}
            })),
            trace_id: None,
        };
        let expected = GatewayNotification::PermissionAsked(PermissionAskedPayload {
            session_id: "s1".into(),
            request_id: "p1".into(),
            tool: "shell".into(),
            prompt: Some("ok?".into()),
        });
        assert_eq!(direct.into_notification(), Some(expected.clone()));
        assert_eq!(nested.into_notification(), Some(expected));
    }

    #[test]
    fn terminal_events_are_recognized() {
        for name in TERMINAL_EVENTS {
            let env = Envelope {
                kind: TYPE_EVENT.into(),
                id: None,
                payload: Some(json!({"sessionID":"s1","event":name,"data":{}})),
                trace_id: None,
            };
            let notification = env.into_notification().unwrap();
            assert!(notification.is_terminal(), "expected terminal: {name}");
        }
        let delta = Envelope {
            kind: TYPE_EVENT.into(),
            id: None,
            payload: Some(json!({"sessionID":"s1","event":EVENT_TEXT_DELTA,"data":{"delta":"oi"}})),
            trace_id: None,
        }
        .into_notification()
        .unwrap();
        assert!(!delta.is_terminal());
    }

    #[test]
    fn permission_reply_vocabulary() {
        assert_eq!(PermissionReply::Once.as_str(), "once");
        assert_eq!(PermissionReply::Always.as_str(), "always");
        assert_eq!(PermissionReply::Reject.as_str(), "reject");
    }
}

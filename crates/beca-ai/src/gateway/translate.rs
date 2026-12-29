//! Tradução de notificações do gateway para eventos do contrato `ai.ctl`.

use serde_json::Value;

use crate::gateway::proto::{
    EVENT_ERROR, EVENT_TEXT_DELTA, EVENT_TEXT_ENDED, GatewayNotification, PermissionAskedPayload,
    PermissionReply,
};
use crate::server::VoiceEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Chat,
    Voice,
}

/// Ação resultante de uma notificação do gateway para a execução atual.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnAction {
    None,
    /// Delta de texto para TTS/UI (o chamador acumula `content`).
    Delta(String),
    /// Fim do turno (sucesso ou erro).
    Done {
        content: String,
        error: Option<String>,
    },
    /// Permissão solicitada; na voz a decisão é sempre `Reject` (fail-closed),
    /// no chat `reply` é `None` até confirmação explícita da UI.
    Permission {
        asked: PermissionAskedPayload,
        reply: Option<PermissionReply>,
        /// Evento a enviar à conexão `submit-voice`, se origem for voz.
        voice_notice: Option<VoiceEvent>,
    },
}

/// Traduz uma notificação, acumulando o texto do turno em `content`.
pub fn translate(
    notification: &GatewayNotification,
    run_id: u64,
    origin: Origin,
    content: &mut String,
) -> TurnAction {
    match notification {
        GatewayNotification::Event { event, data, .. } => match event.as_str() {
            EVENT_TEXT_DELTA => {
                if let Some(delta) = data.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    content.push_str(delta);
                    return TurnAction::Delta(delta.to_string());
                }
                TurnAction::None
            }
            EVENT_TEXT_ENDED => {
                if content.is_empty()
                    && let Some(text) = data.get("text").and_then(Value::as_str)
                {
                    content.push_str(text);
                }
                TurnAction::None
            }
            EVENT_ERROR | "session.execution.failed" => TurnAction::Done {
                content: content.clone(),
                error: Some(extract_error(data).unwrap_or_else(|| "gateway turn failed".into())),
            },
            "session.execution.succeeded" | "session.idle" | "session.deleted" => {
                TurnAction::Done {
                    content: content.clone(),
                    error: None,
                }
            }
            _ => TurnAction::None,
        },
        GatewayNotification::Error { message, .. } => TurnAction::Done {
            content: content.clone(),
            error: Some(message.clone()),
        },
        GatewayNotification::PermissionAsked(asked) => {
            let (reply, voice_notice) = match origin {
                Origin::Chat => (None, None),
                Origin::Voice => {
                    let prompt = asked.prompt.as_deref().unwrap_or("");
                    let text = if prompt.is_empty() {
                        format!("{}\nConfirme no chat.", asked.tool)
                    } else {
                        format!("{}\n{}\nConfirme no chat.", asked.tool, prompt)
                    };
                    (
                        Some(PermissionReply::Reject),
                        Some(VoiceEvent::Confirm {
                            run_id,
                            text: truncate(&text, 320),
                        }),
                    )
                }
            };
            TurnAction::Permission {
                asked: asked.clone(),
                reply,
                voice_notice,
            }
        }
    }
}

/// `message.fast_reply` é um turno completo sem passagem pelo backend.
pub fn fast_reply_events(run_id: u64, text: String) -> [VoiceEvent; 2] {
    [
        VoiceEvent::Delta {
            run_id,
            text: text.clone(),
        },
        VoiceEvent::Done {
            run_id,
            content: text,
            error: None,
        },
    ]
}

fn extract_error(data: &Value) -> Option<String> {
    // Tenta campos conhecidos de erro no payload do gateway
    for key in ["error", "message", "reason", "detail", "description", "err"] {
        if let Some(text) = data.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.trim().to_string());
        }
    }
    // Se houver um campo code, tenta montar "code: message"
    if let Some(code) = data.get("code").and_then(Value::as_str) {
        if let Some(msg) = data.get("message").and_then(Value::as_str) {
            if !msg.trim().is_empty() {
                return Some(format!("{code}: {msg}"));
            }
        }
        return Some(code.trim().to_string());
    }
    None
}

/// Monta uma mensagem de erro descritiva para erros de conexão/transport.
/// Usado quando o erro vem da camada de rede (WebSocket fechado, timeout, etc.)
/// e não do payload JSON do gateway.
pub fn connection_error_message(source: &str, detail: &str) -> String {
    format!("erro de conexão com o gateway ({source}): {detail}")
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::proto::TERMINAL_EVENTS;
    use serde_json::json;

    fn event(name: &str, data: Value) -> GatewayNotification {
        GatewayNotification::Event {
            session_id: "s1".into(),
            event: name.into(),
            data,
        }
    }

    #[test]
    fn accumulates_deltas_and_closes_on_terminal() {
        let mut content = String::new();
        let delta = translate(
            &event(EVENT_TEXT_DELTA, json!({"delta": "Olá"})),
            7,
            Origin::Chat,
            &mut content,
        );
        assert_eq!(delta, TurnAction::Delta("Olá".into()));
        assert_eq!(content, "Olá");
        let done = translate(
            &event("session.execution.succeeded", json!({})),
            7,
            Origin::Chat,
            &mut content,
        );
        assert_eq!(
            done,
            TurnAction::Done {
                content: "Olá".into(),
                error: None
            }
        );
    }

    #[test]
    fn text_ended_is_used_when_no_deltas_arrived() {
        let mut content = String::new();
        translate(
            &event(EVENT_TEXT_ENDED, json!({"text": "resposta final"})),
            1,
            Origin::Voice,
            &mut content,
        );
        let done = translate(
            &event("session.idle", json!({})),
            1,
            Origin::Voice,
            &mut content,
        );
        assert_eq!(
            done,
            TurnAction::Done {
                content: "resposta final".into(),
                error: None
            }
        );
    }

    #[test]
    fn error_events_close_with_error() {
        let mut content = String::new();
        for notification in [
            event(EVENT_ERROR, json!({"error": "model unavailable"})),
            event(
                "session.execution.failed",
                json!({"message": "backend down"}),
            ),
            GatewayNotification::Error {
                code: "POST_FAILED".into(),
                message: "post failed".into(),
            },
        ] {
            let action = translate(&notification, 3, Origin::Chat, &mut content);
            assert!(matches!(action, TurnAction::Done { error: Some(_), .. }));
        }
    }

    #[test]
    fn voice_permission_is_fail_closed_and_emits_confirm() {
        let asked = PermissionAskedPayload {
            session_id: "s1".into(),
            request_id: "p1".into(),
            tool: "shell".into(),
            prompt: Some("executar rm?".into()),
        };
        let mut content = String::new();
        let action = translate(
            &GatewayNotification::PermissionAsked(asked.clone()),
            9,
            Origin::Voice,
            &mut content,
        );
        match action {
            TurnAction::Permission {
                reply,
                voice_notice,
                ..
            } => {
                assert_eq!(reply, Some(PermissionReply::Reject));
                assert!(matches!(
                    voice_notice,
                    Some(VoiceEvent::Confirm { run_id: 9, .. })
                ));
            }
            other => panic!("expected permission, got {other:?}"),
        }
        let chat = translate(
            &GatewayNotification::PermissionAsked(asked),
            9,
            Origin::Chat,
            &mut content,
        );
        assert!(matches!(
            chat,
            TurnAction::Permission {
                reply: None,
                voice_notice: None,
                ..
            }
        ));
    }

    #[test]
    fn fast_reply_becomes_delta_and_done() {
        let [delta, done] = fast_reply_events(4, "resposta rápida".into());
        assert_eq!(
            delta,
            VoiceEvent::Delta {
                run_id: 4,
                text: "resposta rápida".into()
            }
        );
        assert_eq!(
            done,
            VoiceEvent::Done {
                run_id: 4,
                content: "resposta rápida".into(),
                error: None
            }
        );
    }

    #[test]
    fn terminal_event_list_matches_translator() {
        for name in TERMINAL_EVENTS {
            let mut content = String::new();
            let action = translate(&event(name, json!({})), 1, Origin::Chat, &mut content);
            assert!(
                matches!(action, TurnAction::Done { .. }),
                "not terminal: {name}"
            );
        }
    }
}

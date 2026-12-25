use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tool::{ToolCall, ToolOutput};

/// Mensagem do histórico do agente no formato OpenAI-compatible
/// (inclui `assistant.tool_calls` e `role: tool`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System {
        content: String,
    },
    User {
        content: String,
    },
    Assistant {
        #[serde(default)]
        content: String,
        #[serde(default)]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Assistant {
            content: content.into(),
            tool_calls: Vec::new(),
        }
    }

    pub fn assistant_tool_calls(content: String, tool_calls: Vec<ToolCall>) -> Self {
        Self::Assistant {
            content,
            tool_calls,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, output: ToolOutput) -> Self {
        Self::Tool {
            tool_call_id: tool_call_id.into(),
            content: output.content,
            is_error: output.is_error,
        }
    }

    pub fn role_str(&self) -> &'static str {
        match self {
            Self::System { .. } => "system",
            Self::User { .. } => "user",
            Self::Assistant { .. } => "assistant",
            Self::Tool { .. } => "tool",
        }
    }

    pub fn content(&self) -> &str {
        match self {
            Self::System { content }
            | Self::User { content }
            | Self::Assistant { content, .. }
            | Self::Tool { content, .. } => content,
        }
    }

    /// Serializa para o payload de `/v1/chat/completions`.
    pub fn to_api_value(&self) -> Value {
        match self {
            Self::System { content } => json!({"role": "system", "content": content}),
            Self::User { content } => json!({"role": "user", "content": content}),
            Self::Assistant {
                content,
                tool_calls,
            } => {
                if tool_calls.is_empty() {
                    json!({"role": "assistant", "content": content})
                } else {
                    let calls: Vec<Value> = tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {
                                    "name": call.name,
                                    "arguments": call.arguments,
                                }
                            })
                        })
                        .collect();
                    json!({
                        "role": "assistant",
                        "content": if content.trim().is_empty() { Value::Null } else { json!(content) },
                        "tool_calls": calls,
                    })
                }
            }
            Self::Tool {
                tool_call_id,
                content,
                is_error,
            } => {
                // OpenAI não tem campo `is_error`; prefixa a saída para o modelo
                // distinguir erro de sucesso.
                let content = if *is_error {
                    format!("error: {content}")
                } else {
                    content.clone()
                };
                json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": content,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_transcript_round_trips_as_plain_user_message() {
        let transcript = "Qual é a capital do Brasil? É Brasília, não é?";
        let message = Message::user(transcript);
        assert_eq!(message.role_str(), "user");
        assert_eq!(message.content(), transcript);
        assert_eq!(
            message.to_api_value(),
            json!({"role": "user", "content": transcript})
        );

        let encoded = serde_json::to_string(&message).unwrap();
        let decoded: Message = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(decoded.to_api_value(), message.to_api_value());
    }
}

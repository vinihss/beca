use std::io::{BufRead, BufReader};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::Message;
use crate::tool::{ToolCall, ToolDefinition};

/// Configuração do provedor OpenAI-compatible (chat completions).
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub url: String,
    pub api_key: String,
    pub model: String,
    /// Modelos tentados em ordem quando o principal falha antes de emitir saída.
    pub fallback_models: Vec<String>,
}

impl ProviderConfig {
    /// Lista de modelos na ordem de tentativa, sem duplicatas/vazios.
    pub fn candidate_models(&self) -> Vec<String> {
        candidates(&self.model, &self.fallback_models)
    }
}

/// Monta a cadeia de modelos (principal + fallbacks), ignorando vazios e duplicados.
pub fn candidates(primary: &str, fallbacks: &[String]) -> Vec<String> {
    let mut models = Vec::new();
    for raw in std::iter::once(primary).chain(fallbacks.iter().map(String::as_str)) {
        let model = raw.trim();
        if !model.is_empty() && !models.iter().any(|existing| existing == model) {
            models.push(model.to_string());
        }
    }
    models
}

impl ProviderConfig {
    pub fn endpoint(&self) -> String {
        let base = self.url.trim().trim_end_matches('/');
        if base.is_empty() {
            return String::new();
        }
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/chat/completions")
        } else {
            format!("{base}/v1/chat/completions")
        }
    }
}

/// Resultado de uma rodada de streaming do modelo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Turn {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
}

/// Porta de backend de chat. Implementações executam uma rodada (modelo →
/// texto e/ou tool calls); o loop de ferramentas fica em `Agent`.
pub trait ChatBackend: Send + Sync {
    fn stream_turn(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        cancel: &AtomicBool,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<Turn, String>;
}

/// Backend HTTP OpenAI-compatible com streaming SSE e acúmulo de tool calls.
pub struct HttpBackend {
    config: ProviderConfig,
    /// Índice do último modelo que funcionou (mantém o fallback nas rodadas seguintes).
    active: Mutex<usize>,
}

impl HttpBackend {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            config,
            active: Mutex::new(0),
        }
    }

    pub fn endpoint(&self) -> String {
        self.config.endpoint()
    }

    pub fn request_body(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Value {
        let messages: Vec<Value> = messages.iter().map(Message::to_api_value).collect();
        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": true,
        });
        if !tools.is_empty() {
            body["tools"] = json!(
                tools
                    .iter()
                    .map(|tool| json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        }
                    }))
                    .collect::<Vec<_>>()
            );
            body["tool_choice"] = json!("auto");
        }
        body
    }
}

#[derive(Debug, Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Debug, Default)]
struct Accumulator {
    content: String,
    calls: Vec<PartialCall>,
}

impl Accumulator {
    fn apply(&mut self, event: &Value, on_delta: &mut dyn FnMut(&str)) -> Result<(), String> {
        if let Some(error) = event.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
                .unwrap_or("unknown provider error");
            return Err(format!("provider error: {message}"));
        }
        // Formato nativo OpenAI (`choices[].delta`) e eventos q-rs (`type`).
        if event.get("type").and_then(Value::as_str) == Some("delta") {
            if let Some(content) = event.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                self.content.push_str(content);
                on_delta(content);
            }
            return Ok(());
        }
        if event.get("type").and_then(Value::as_str) == Some("finished") {
            return Ok(());
        }
        let Some(choices) = event.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        let Some(choice) = choices.first() else {
            return Ok(());
        };
        if let Some(content) = choice
            .pointer("/delta/content")
            .or_else(|| choice.pointer("/message/content"))
            .and_then(Value::as_str)
            && !content.is_empty()
        {
            self.content.push_str(content);
            on_delta(content);
        }
        if let Some(calls) = choice
            .pointer("/delta/tool_calls")
            .or_else(|| choice.pointer("/message/tool_calls"))
            .and_then(Value::as_array)
        {
            for (position, call) in calls.iter().enumerate() {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|index| index as usize)
                    .unwrap_or(position);
                while self.calls.len() <= index {
                    self.calls.push(PartialCall::default());
                }
                let slot = &mut self.calls[index];
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    slot.id = id.to_string();
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    slot.name.push_str(name);
                }
                if let Some(arguments) = call.pointer("/function/arguments") {
                    match arguments {
                        Value::String(chunk) => slot.arguments.push_str(chunk),
                        Value::Null => {}
                        other => slot.arguments.push_str(&other.to_string()),
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Turn {
        let tool_calls = self
            .calls
            .into_iter()
            .enumerate()
            .filter(|(_, call)| !call.name.trim().is_empty())
            .map(|(index, call)| {
                let arguments = call.arguments.trim();
                let arguments = if arguments.is_empty() {
                    "{}".to_string()
                } else {
                    arguments.to_string()
                };
                ToolCall {
                    id: if call.id.is_empty() {
                        format!("call-{index}")
                    } else {
                        call.id
                    },
                    name: call.name.trim().to_string(),
                    arguments,
                }
            })
            .collect();
        Turn {
            content: self.content,
            tool_calls,
        }
    }
}

impl HttpBackend {
    fn stream_model(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        cancel: &AtomicBool,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<Turn, String> {
        let url = self.config.endpoint();
        if url.is_empty() {
            return Err("ai.url is not configured".into());
        }
        let body = self.request_body(model, messages, tools).to_string();
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(300))
            .build();
        let mut request = agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "text/event-stream");
        if !self.config.api_key.trim().is_empty() {
            request = request.set(
                "Authorization",
                &format!("Bearer {}", self.config.api_key.trim()),
            );
        }
        let response = match request.send_string(&body) {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                let text = response.into_string().unwrap_or_default();
                let excerpt: String = text.chars().take(400).collect();
                return Err(format!("agent request failed: HTTP {status}: {excerpt}"));
            }
            Err(error) => return Err(format!("agent request failed: {error}")),
        };
        let is_sse = response
            .header("content-type")
            .map(|value| value.to_ascii_lowercase().contains("text/event-stream"))
            .unwrap_or(false);
        let mut acc = Accumulator::default();
        if !is_sse {
            let text = response
                .into_string()
                .map_err(|error| format!("agent response read failed: {error}"))?;
            let value: Value = serde_json::from_str(&text)
                .map_err(|error| format!("agent response is not valid JSON: {error}"))?;
            acc.apply(&value, on_delta)?;
            return Ok(acc.finish());
        }
        let reader = BufReader::new(response.into_reader());
        for line in reader.lines() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let line = line.map_err(|error| format!("agent stream read failed: {error}"))?;
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                break;
            }
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            acc.apply(&event, on_delta)?;
        }
        Ok(acc.finish())
    }
}

impl ChatBackend for HttpBackend {
    fn stream_turn(
        &self,
        model: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        cancel: &AtomicBool,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<Turn, String> {
        let url = self.config.endpoint();
        if url.is_empty() {
            return Err("ai.url is not configured".into());
        }
        let models = candidates(model, &self.config.fallback_models);
        if models.is_empty() {
            return Err("ai.model is not configured".into());
        }
        let mut index = {
            let active = self
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if *active < models.len() { *active } else { 0 }
        };
        let mut last_error = None;
        for _ in 0..models.len() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let candidate = &models[index];
            let mut emitted = false;
            let result = {
                let mut attempt_delta = |delta: &str| {
                    if !delta.is_empty() {
                        emitted = true;
                        on_delta(delta);
                    }
                };
                self.stream_model(candidate, messages, tools, cancel, &mut attempt_delta)
            };
            match result {
                Ok(turn) => {
                    *self
                        .active
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()) = index;
                    return Ok(turn);
                }
                Err(error) => {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("cancelled".into());
                    }
                    if emitted {
                        return Err(error);
                    }
                    let next_index = (index + 1) % models.len();
                    if models.len() > 1 {
                        eprintln!(
                            "[agent] model {} failed: {}; trying {}",
                            candidate, error, models[next_index]
                        );
                    } else {
                        eprintln!("[agent] model {} failed: {}", candidate, error);
                    }
                    last_error = Some(error);
                    index = next_index;
                }
            }
        }
        Err(last_error.unwrap_or_else(|| "all models failed".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_streamed_content_and_tool_calls_by_index() {
        let mut acc = Accumulator::default();
        let mut deltas = String::new();
        let mut on_delta = |chunk: &str| deltas.push_str(chunk);
        acc.apply(
            &json!({"choices":[{"delta":{"content":"Ol"}}]}),
            &mut on_delta,
        )
        .unwrap();
        acc.apply(
            &json!({"choices":[{"delta":{"content":"á"}}]}),
            &mut on_delta,
        )
        .unwrap();
        // tool call fragmentado em dois chunks
        acc.apply(
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"fs_read","arguments":"{\"pa"}}]}}]}),
            &mut on_delta,
        )
        .unwrap();
        acc.apply(
            &json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.txt\"}"}}]}}]}),
            &mut on_delta,
        )
        .unwrap();
        let turn = acc.finish();
        assert_eq!(deltas, "Olá");
        assert_eq!(turn.content, "Olá");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call-1");
        assert_eq!(turn.tool_calls[0].name, "fs_read");
        assert_eq!(turn.tool_calls[0].arguments, r#"{"path":"a.txt"}"#);
    }

    #[test]
    fn endpoint_handles_base_v1_and_full_paths() {
        let cfg = |url: &str| ProviderConfig {
            url: url.into(),
            api_key: String::new(),
            model: "m".into(),
            fallback_models: Vec::new(),
        };
        assert_eq!(
            cfg("http://h:1").endpoint(),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            cfg("http://h:1/").endpoint(),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            cfg("http://h:1/v1").endpoint(),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            cfg("http://h:1/v1/".trim_end_matches('/')).endpoint(),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            cfg("http://h:1/v1/chat/completions").endpoint(),
            "http://h:1/v1/chat/completions"
        );
    }

    #[test]
    fn request_body_exposes_tools_only_when_present() {
        let backend = HttpBackend::new(ProviderConfig {
            url: "http://h".into(),
            api_key: String::new(),
            model: "m".into(),
            fallback_models: Vec::new(),
        });
        let messages = vec![Message::user("oi")];
        let body = backend.request_body("m", &messages, &[]);
        assert!(body.get("tools").is_none());
        let def = ToolDefinition {
            name: "fs_list".into(),
            description: "list".into(),
            parameters: json!({"type":"object"}),
        };
        let body = backend.request_body("m", &messages, &[def]);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["tools"][0]["function"]["name"], "fs_list");
    }

    #[test]
    fn candidates_keep_primary_then_fallbacks_without_duplicates() {
        assert_eq!(
            candidates(
                " primary ",
                &[
                    String::new(),
                    " fallback ".into(),
                    "primary".into(),
                    "fallback".into(),
                    "other".into(),
                ]
            ),
            vec!["primary", "fallback", "other"]
        );
    }

    #[test]
    fn propagates_streamed_provider_errors() {
        let mut acc = Accumulator::default();
        let error = acc
            .apply(&json!({"error":{"message":"boom"}}), &mut |_| {})
            .unwrap_err();
        assert!(error.contains("boom"));
    }
}

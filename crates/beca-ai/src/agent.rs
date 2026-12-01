use std::io::{BufRead, BufReader};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

#[derive(Debug, Clone, Default)]
pub struct AgentConfig {
    pub url: String,
    pub model: String,
    pub system_prompt: String,
}

impl AgentConfig {
    fn endpoint(&self) -> String {
        let base = self.url.trim_end_matches('/');
        if base.is_empty() {
            return String::new();
        }
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/v1/chat/completions")
        }
    }
}

pub fn stream_reply(
    config: &AgentConfig,
    messages: &[Value],
    cancel: &Arc<AtomicBool>,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let url = config.endpoint();
    if url.is_empty() {
        return Err("ai.url is not configured".to_string());
    }
    let body = json!({
        "model": config.model,
        "messages": messages,
        "stream": true,
    })
    .to_string();

    let response = ureq::post(&url)
        .set("Content-Type", "application/json")
        .send_string(&body)
        .map_err(|error| format!("agent request failed: {error}"))?;

    let mut answer = String::new();
    for line in BufReader::new(response.into_reader()).lines() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(answer);
        }
        let line = line.map_err(|error| format!("agent stream read failed: {error}"))?;
        let Some(data) = line.trim().strip_prefix("data: ") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(error) = event
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return Err(format!("agent stream error: {error}"));
        }
        match event.get("type").and_then(|t| t.as_str()) {
            Some("delta") => {
                if let Some(content) = event.get("content").and_then(|c| c.as_str())
                    && !content.is_empty()
                {
                    answer.push_str(content);
                    on_delta(content);
                }
            }
            Some("finished") => break,
            _ => {
                if let Some(content) = event
                    .get("choices")
                    .and_then(|c| c.as_array().and_then(|a| a.first()))
                    .and_then(|c| c.get("delta"))
                    .and_then(|d| d.get("content"))
                    .and_then(|c| c.as_str())
                    && !content.is_empty()
                {
                    answer.push_str(content);
                    on_delta(content);
                }
            }
        }
    }
    Ok(answer)
}

fn _assert_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AgentConfig>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_appends_openai_compatible_path_once() {
        let config = AgentConfig {
            url: "http://127.0.0.1:8787/".into(),
            model: "test".into(),
            system_prompt: String::new(),
        };
        assert_eq!(
            config.endpoint(),
            "http://127.0.0.1:8787/v1/chat/completions"
        );

        let config = AgentConfig {
            url: "http://127.0.0.1:8787/v1/chat/completions".into(),
            ..AgentConfig::default()
        };
        assert_eq!(
            config.endpoint(),
            "http://127.0.0.1:8787/v1/chat/completions"
        );
    }
}

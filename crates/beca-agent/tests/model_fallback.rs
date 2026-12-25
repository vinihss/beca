//! Fallback automático de modelo: quando o principal falha antes de emitir
//! saída (ex.: HTTP 429), o backend tenta o próximo modelo da lista.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use beca_agent::agent::{Agent, LoopLimits};
use beca_agent::policy::ToolPolicy;
use beca_agent::provider::{HttpBackend, ProviderConfig};
use beca_agent::registry::ToolRegistry;
use serde_json::Value;

struct FakeResponse {
    status: &'static str,
    content_type: &'static str,
    body: String,
}

fn fake_provider(responses: Vec<FakeResponse>, seen_models: mpsc::Sender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = rest.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            seen_models
                .send(request["model"].as_str().unwrap_or_default().to_string())
                .unwrap();

            let reply = format!(
                "HTTP/1.1 {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n{}",
                response.status, response.content_type, response.body
            );
            stream.write_all(reply.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });
    format!("http://{addr}")
}

#[test]
fn retries_with_fallback_model_after_http_429() {
    let sse = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({"choices":[{"delta":{"content":"resposta do fallback"}}]})
    );
    let (seen_tx, seen_rx) = mpsc::channel();
    let url = fake_provider(
        vec![
            FakeResponse {
                status: "429 Too Many Requests",
                content_type: "application/json",
                body: r#"{"error":{"message":"rate limit exceeded"}}"#.into(),
            },
            FakeResponse {
                status: "200 OK",
                content_type: "text/event-stream",
                body: sse,
            },
        ],
        seen_tx,
    );

    let registry = ToolRegistry::new(ToolPolicy::new(
        std::env::temp_dir(),
        "home",
        vec![],
        vec![],
    ));
    let backend = HttpBackend::new(ProviderConfig {
        url,
        api_key: String::new(),
        model: "primary/model".into(),
        fallback_models: vec!["fallback/model".into()],
    });
    let agent = Agent {
        backend: &backend,
        registry: &registry,
        model: "primary/model".into(),
        limits: LoopLimits::default(),
    };
    let mut messages = vec![beca_agent::Message::user("oi")];
    let mut deltas = String::new();
    let outcome = agent
        .run(&mut messages, &AtomicBool::new(false), &mut |event| {
            if let beca_agent::AgentEvent::Delta(text) = event {
                deltas.push_str(&text);
            }
        })
        .expect("fallback should succeed");

    assert_eq!(outcome.content, "resposta do fallback");
    assert_eq!(deltas, "resposta do fallback");
    assert_eq!(seen_rx.recv().unwrap(), "primary/model");
    assert_eq!(seen_rx.recv().unwrap(), "fallback/model");
}

//! Teste do fluxo `question` através do loop do agente com asker callback.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use beca_agent::agent::{Agent, LoopLimits};
use beca_agent::policy::ToolPolicy;
use beca_agent::provider::{HttpBackend, ProviderConfig};
use beca_agent::registry::ToolRegistry;
use beca_agent::tools::question::QuestionTool;
use serde_json::Value;

fn fake_provider(sse: Vec<String>, seen_bodies: mpsc::Sender<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for response_body in sse {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(rest) = lower.strip_prefix("content-length:") {
                    content_length = rest.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            seen_bodies
                .send(String::from_utf8_lossy(&body).into_owned())
                .unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{response_body}"
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });
    format!("http://{addr}")
}

#[test]
fn question_blocks_for_asker_answer_and_returns_tool_message() {
    let (seen_tx, seen_rx) = mpsc::channel();
    let first_chunk = serde_json::json!({"choices":[{"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"q1","type":"function","function":{"name":"question","arguments":"{\"question\":\"Qual cor?\",\"options\":[\"Azul\",\"Verde\"]}"}}]}}]});
    let first = format!("data: {first_chunk}\n\ndata: [DONE]\n\n");
    let second_chunk = serde_json::json!({"choices":[{"delta":{"content":"Escolhido: Azul"}}]});
    let second = format!("data: {second_chunk}\n\ndata: [DONE]\n\n");
    let url = fake_provider(vec![first, second], seen_tx);

    let mut registry = ToolRegistry::new(ToolPolicy::new(
        std::env::temp_dir(),
        "home",
        vec![],
        vec![],
    ));
    registry.register(QuestionTool).unwrap();

    let backend = HttpBackend::new(ProviderConfig {
        url,
        api_key: String::new(),
        model: "fake/model".into(),
        fallback_models: Vec::new(),
    });
    let agent = Agent {
        backend: &backend,
        registry: &registry,
        model: "fake/model".into(),
        limits: LoopLimits::default(),
    };
    let mut messages = vec![beca_agent::Message::user("pergunte a cor")];
    let mut asked = None;
    let outcome = agent
        .run_with_callbacks(
            &mut messages,
            &AtomicBool::new(false),
            &mut |_event| {},
            &mut |_, _, _| false,
            &mut |question, options, free_text| {
                asked = Some((question.to_string(), options.to_vec(), free_text));
                Some("Azul".into())
            },
            0,
        )
        .unwrap();
    assert_eq!(
        asked,
        Some((
            "Qual cor?".to_string(),
            vec!["Azul".to_string(), "Verde".to_string()],
            true
        ))
    );
    assert_eq!(outcome.content, "Escolhido: Azul");
    let first_body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    assert_eq!(
        first_body["messages"].as_array().unwrap().last().unwrap()["role"],
        "user"
    );
    let second_body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    let tool_message = second_body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(tool_message["role"], "tool");
    assert_eq!(tool_message["content"], "Azul");
}

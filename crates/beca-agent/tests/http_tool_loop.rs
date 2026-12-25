//! Teste ponta a ponta do harness via HTTP local: o modelo pede `fs_read`,
//! o loop autoriza/executa, devolve `role: tool` e recebe a resposta final.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use beca_agent::agent::{Agent, LoopLimits};
use beca_agent::policy::ToolPolicy;
use beca_agent::provider::{HttpBackend, ProviderConfig};
use beca_agent::registry::ToolRegistry;
use beca_agent::tools::fs::ReadTool;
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
fn streams_tool_call_executes_fs_read_and_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "hello from file\nsecond line\n").unwrap();
    let abs = file.to_string_lossy().escape_default().to_string();

    let chunk1 = serde_json::json!({"choices":[{"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"fs_read","arguments":"{\"path\":\""}}]}}]});
    let chunk2 = serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments": format!("{}\"}}", abs)}}]}}]});
    let first = format!("data: {chunk1}\n\ndata: {chunk2}\n\ndata: [DONE]\n\n");
    let second = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({"choices":[{"delta":{"content":"O arquivo diz: "}}]}),
        serde_json::json!({"choices":[{"delta":{"content":"hello from file"}}]})
    );

    let (seen_tx, seen_rx) = mpsc::channel();
    let url = fake_provider(vec![first, second], seen_tx);

    let mut registry = ToolRegistry::new(ToolPolicy::new(
        dir.path().to_path_buf(),
        "home",
        vec![],
        vec![],
    ));
    registry.register(ReadTool).unwrap();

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
    let mut messages = vec![beca_agent::Message::user("leia notes.txt")];
    let mut deltas = String::new();
    let mut tool_finished = false;
    let outcome = agent
        .run(
            &mut messages,
            &AtomicBool::new(false),
            &mut |event| match event {
                beca_agent::AgentEvent::Delta(text) => deltas.push_str(&text),
                beca_agent::AgentEvent::ToolFinished { name, is_error, .. } => {
                    assert_eq!(name, "fs_read");
                    assert!(!is_error);
                    tool_finished = true;
                }
                _ => {}
            },
        )
        .unwrap();

    assert_eq!(outcome.rounds, 2);
    assert_eq!(outcome.content, "O arquivo diz: hello from file");
    assert_eq!(deltas, "O arquivo diz: hello from file");
    assert!(tool_finished);

    let first_body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    assert_eq!(first_body["tools"][0]["function"]["name"], "fs_read");
    assert_eq!(first_body["stream"], true);
    assert_eq!(first_body["tool_choice"], "auto");
    let second_body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    let tool_message = second_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("role: tool sent back to model");
    assert_eq!(tool_message["tool_call_id"], "call_1");
    assert!(
        tool_message["content"]
            .as_str()
            .unwrap()
            .contains("hello from file")
    );
}

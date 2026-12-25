//! Teste do loop completo com `subagent` via provider SSE falso: o subagente
//! executa uma ferramenta com contexto isolado e devolve o resultado ao pai.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, mpsc};

use beca_agent::agent::{Agent, LoopLimits};
use beca_agent::provider::{HttpBackend, ProviderConfig};
use beca_agent::registry_from_config;
use beca_core::config::AiModuleConfig;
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

fn tool_call_sse(id: &str, name: &str, arguments: &str) -> String {
    let chunk = serde_json::json!({"choices":[{"delta":{"role":"assistant","tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":arguments}}]}}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn text_sse(text: &str) -> String {
    let chunk = serde_json::json!({"choices":[{"delta":{"content":text}}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

#[test]
fn subagent_runs_without_recursion_and_returns_answer() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, "hello from file\n").unwrap();
    let abs = file.to_string_lossy().escape_default().to_string();

    let (seen_tx, seen_rx) = mpsc::channel();
    let url = fake_provider(
        vec![
            tool_call_sse(
                "call_sub",
                "subagent",
                &format!(r#"{{"task":"read {abs}"}}"#),
            ),
            tool_call_sse("call_read", "fs_read", &format!(r#"{{"path":"{abs}"}}"#)),
            text_sse("file says: hello from file"),
            text_sse("done: file says: hello from file"),
        ],
        seen_tx,
    );

    let mut cfg = AiModuleConfig {
        url: url.clone(),
        model: "fake/model".into(),
        system_prompt: "sys".into(),
        ..Default::default()
    };
    cfg.memory.enabled = false;
    cfg.skills.enabled = false;
    cfg.mcp.enabled = false;
    cfg.tools.scope = "all".into();
    cfg.tools.shell_enabled = false;
    cfg.tools.shell_sessions_enabled = false;
    cfg.tools.patch_enabled = false;
    cfg.tools.web_enabled = false;

    let registry = registry_from_config(&cfg);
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
    let mut messages = vec![beca_agent::Message::user("delegue a leitura")];
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let events_in = events.clone();
    let mut deltas = String::new();
    let outcome = agent
        .run_with_callbacks(
            &mut messages,
            &AtomicBool::new(false),
            &mut |event| match event {
                beca_agent::AgentEvent::Delta(delta) => deltas.push_str(&delta),
                beca_agent::AgentEvent::ToolStarted { name, .. } => {
                    events_in.lock().unwrap().push(format!("start:{name}"));
                }
                beca_agent::AgentEvent::ToolFinished { name, is_error, .. } => {
                    events_in
                        .lock()
                        .unwrap()
                        .push(format!("finish:{name}:{is_error}"));
                }
                _ => {}
            },
            &mut |_, _, _| true,
            &mut |_, _, _| None,
            0,
        )
        .unwrap();

    assert_eq!(outcome.content, "done: file says: hello from file");
    assert_eq!(deltas, "done: file says: hello from file");
    let events = events.lock().unwrap().clone();
    assert!(events.contains(&"start:subagent".to_string()));
    assert!(events.contains(&"start:subagent:fs_read".to_string()));
    assert!(events.contains(&"finish:subagent:fs_read:false".to_string()));

    let parent_body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    let parent_tools: Vec<&str> = parent_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(parent_tools.contains(&"subagent"));

    let child_body: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    let child_tools: Vec<&str> = child_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(child_tools.contains(&"fs_read"));
    assert!(!child_tools.contains(&"subagent"), "child must not recurse");
    assert!(
        child_body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Subagente")
    );

    let child_second: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    assert_eq!(
        child_second["messages"].as_array().unwrap().last().unwrap()["role"],
        "tool"
    );
    assert!(
        child_second["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("hello from file")
    );

    let parent_second: Value = serde_json::from_str(&seen_rx.recv().unwrap()).unwrap();
    let parent_tool_result = parent_second["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(parent_tool_result["role"], "tool");
    assert!(
        parent_tool_result["content"]
            .as_str()
            .unwrap()
            .contains("file says: hello from file")
    );
}

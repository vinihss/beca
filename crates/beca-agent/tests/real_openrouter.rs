//! Teste real contra OpenRouter (ignorado por padrão; requer chave).
//! Rode com:
//!   cargo test -p beca-agent --test real_openrouter -- --ignored --nocapture

use std::sync::atomic::AtomicBool;

use beca_agent::agent::{Agent, LoopLimits};
use beca_agent::provider::{HttpBackend, ProviderConfig};
use beca_agent::registry_from_config;

fn api_key() -> Option<String> {
    if let Ok(key) = std::env::var("OPENROUTER_API_KEY")
        && !key.trim().is_empty()
    {
        return Some(key.trim().to_string());
    }
    let home = std::env::var_os("HOME")?;
    let path = std::path::PathBuf::from(home).join(".config/beca/ai.key");
    std::fs::read_to_string(path)
        .ok()
        .map(|key| key.trim().to_string())
}

#[test]
#[ignore = "requires network + OpenRouter API key"]
fn real_model_calls_fs_read_and_answers() {
    let Some(api_key) = api_key() else {
        eprintln!("no API key, skipping");
        return;
    };
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let dir = tempfile::Builder::new()
        .prefix("beca-agent-test-")
        .tempdir_in(home.join(".cache"))
        .unwrap();
    let file = dir.path().join("segredo.txt");
    let marker = "marcador-42-beca";
    std::fs::write(&file, format!("{marker}\n")).unwrap();

    let registry = registry_from_config(&beca_core::config::AiModuleConfig::default());
    let backend = HttpBackend::new(ProviderConfig {
        url: "https://openrouter.ai/api/v1".into(),
        api_key,
        model: "openrouter/free".into(),
        fallback_models: Vec::new(),
    });
    let agent = Agent {
        backend: &backend,
        registry: &registry,
        model: "openrouter/free".into(),
        limits: LoopLimits::default(),
    };
    let prompt = format!(
        "Use a ferramenta fs_read para ler o arquivo {} e responda apenas com o conteúdo exato da primeira linha.",
        file.display()
    );
    let mut messages = vec![beca_agent::Message::user(prompt)];
    let mut tools_used = Vec::new();
    let outcome = agent
        .run_with_approver(
            &mut messages,
            &AtomicBool::new(false),
            &mut |event| match event {
                beca_agent::AgentEvent::ToolStarted { name, .. } => {
                    eprintln!("[tool] started {name}");
                }
                beca_agent::AgentEvent::ToolFinished {
                    name,
                    is_error,
                    output,
                } => {
                    eprintln!("[tool] finished {name} error={is_error} output={output:.160}");
                    tools_used.push(name);
                }
                _ => {}
            },
            &mut |name, arguments, reason| {
                eprintln!("[confirm] {name} {arguments} ({reason})");
                true
            },
        )
        .unwrap();
    eprintln!("[answer] {}\n[rounds] {}", outcome.content, outcome.rounds);
    assert!(
        tools_used.iter().any(|name| name == "fs_read"),
        "model did not call fs_read: {tools_used:?}"
    );
    assert!(
        outcome.content.contains(marker),
        "answer: {}",
        outcome.content
    );
    drop(dir);
}

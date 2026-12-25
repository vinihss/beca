//! Adaptador do harness `beca-agent` para a configuração do Beca.

pub use beca_agent::{
    Agent, AgentEvent, AgentOutcome, ChatBackend, Decision, HttpBackend, LoopLimits, Message,
    ProviderConfig, ToolPolicy, ToolRegistry, Turn, VOICE_SPEECH_HINT, registry_from_config,
    system_prompt_for_input, system_prompt_with_context,
};
use beca_core::config::AiModuleConfig;

/// Monta o backend OpenAI-compatible a partir de `[modules.ai]`.
pub fn backend_from_config(cfg: &AiModuleConfig) -> HttpBackend {
    HttpBackend::new(ProviderConfig {
        url: cfg.url.clone(),
        api_key: cfg.resolved_api_key(),
        model: cfg.model.clone(),
        fallback_models: cfg.fallback_models.clone(),
    })
}

/// Limites do loop a partir de `[modules.ai.tools]`.
pub fn limits_from_config(cfg: &AiModuleConfig) -> LoopLimits {
    LoopLimits {
        max_rounds: cfg.tools.max_tool_rounds,
        max_calls_per_round: cfg.tools.max_calls_per_round,
        max_output_bytes: cfg.tools.max_output_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_appends_openai_compatible_path_once() {
        let cfg = AiModuleConfig {
            url: "http://127.0.0.1:8787/".into(),
            model: "test".into(),
            ..AiModuleConfig::default()
        };
        assert_eq!(
            backend_from_config(&cfg).endpoint(),
            "http://127.0.0.1:8787/v1/chat/completions"
        );
        let cfg = AiModuleConfig {
            url: "http://127.0.0.1:8787/v1/chat/completions".into(),
            ..AiModuleConfig::default()
        };
        assert_eq!(
            backend_from_config(&cfg).endpoint(),
            "http://127.0.0.1:8787/v1/chat/completions"
        );
    }
}

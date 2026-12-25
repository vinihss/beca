//! Harness de agente (tool-calling loop) do Beca.
//!
//! Crate independente de Slint: contratos (`Tool`, `ToolRegistry`), política de
//! permissões (`ToolPolicy`), provider OpenAI-compatible com streaming SSE,
//! loop de rodadas (`Agent`), memória/skills, cliente MCP e ferramentas
//! nativas (`fs_*`, `shell`, `shell_session`, `web_*`, `question`, `memory`,
//! `skill`, `subagent`, `beca_*`). O `beca-ai` usa este crate para a UI.

pub mod agent;
pub mod context;
pub mod mcp;
pub mod memory;
pub mod message;
pub(crate) mod paths;
pub mod policy;
pub mod process;
pub mod provider;
pub mod registry;
pub mod skills;
pub mod tool;
pub mod tools;

use std::sync::Arc;

use beca_core::config::AiModuleConfig;

pub use agent::{Agent, AgentEvent, AgentHooks, AgentOutcome, LoopLimits};
pub use context::{VOICE_SPEECH_HINT, system_prompt_for_input, system_prompt_with_context};
pub use memory::{MemoryEntry, MemoryStore};
pub use message::Message;
pub use policy::{Decision, ToolPolicy};
pub use provider::{ChatBackend, HttpBackend, ProviderConfig, Turn};
pub use registry::{ToolRegistry, WeakToolRegistry};
pub use skills::{Skill, SkillStore};
pub use tool::{Tool, ToolCall, ToolContext, ToolDefinition, ToolOutput};

/// Monta o registro de ferramentas conforme `[modules.ai]` (política e
/// toggles em `[modules.ai.tools]`, mais memória, skills e MCP). Servidores
/// MCP habilitados registram suas ferramentas em background.
pub fn registry_from_config(cfg: &AiModuleConfig) -> ToolRegistry {
    let tools_cfg = &cfg.tools;
    let policy = ToolPolicy::from_config(tools_cfg);
    let mut registry = ToolRegistry::new(policy);
    registry.set_disabled_tools(tools_cfg.disabled_tools.iter().cloned());
    if !tools_cfg.enabled {
        return registry;
    }
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    for tool in tools::fs_tools() {
        register_boxed(&mut registry, tool);
    }
    if tools_cfg.patch_enabled {
        register_boxed(&mut registry, Box::new(tools::patch::PatchTool));
    }
    if tools_cfg.shell_enabled {
        register_boxed(
            &mut registry,
            Box::new(tools::shell::ShellTool::new(
                tools_cfg.shell_timeout_secs,
                home.clone(),
            )),
        );
    }
    if tools_cfg.shell_sessions_enabled {
        register_boxed(
            &mut registry,
            Box::new(tools::shell_session::ShellSessionTool::new(home)),
        );
    }
    if tools_cfg.web_enabled {
        let has_search_mcp = cfg.mcp.enabled
            && cfg
                .mcp
                .servers
                .keys()
                .any(|name| name.to_ascii_lowercase().contains("search"));
        if has_search_mcp {
            eprintln!(
                "[agent] aviso: `web_enabled` está ativo e um servidor MCP de busca está \
                 configurado; prefira o MCP (`mcp_<servidor>_<tool>`). `web_fetch`/`web_search` \
                 Rust serão descontinuados — não crie novas tools Rust para capacidades externas."
            );
        }
        register_boxed(
            &mut registry,
            Box::new(tools::web::WebFetchTool {
                timeout_secs: tools_cfg.shell_timeout_secs.max(10),
            }),
        );
        register_boxed(
            &mut registry,
            Box::new(tools::web::WebSearchTool::from_config(tools_cfg)),
        );
    }
    register_boxed(&mut registry, Box::new(tools::question::QuestionTool));
    if cfg.memory.enabled {
        register_boxed(
            &mut registry,
            Box::new(tools::memory::MemoryTool::new(Arc::new(
                MemoryStore::from_config(&cfg.memory),
            ))),
        );
    }
    if cfg.skills.enabled {
        register_boxed(
            &mut registry,
            Box::new(tools::skills::SkillTool::new(Arc::new(
                SkillStore::from_config(&cfg.skills),
            ))),
        );
    }
    if tools_cfg.subagent_enabled {
        let weak = registry.downgrade();
        register_boxed(
            &mut registry,
            Box::new(tools::subagent::SubagentTool::new(cfg.clone(), weak)),
        );
    }
    register_boxed(&mut registry, Box::new(tools::beca::LaunchAppTool));
    register_boxed(&mut registry, Box::new(tools::beca::HyprlandTool));
    if tools_cfg.desktop_enabled {
        register_boxed(
            &mut registry,
            Box::new(tools::notify::NotifyTool::default()),
        );
        register_boxed(
            &mut registry,
            Box::new(tools::clipboard::ClipboardTool::new(
                tools_cfg.clipboard_read_ask,
            )),
        );
        register_boxed(&mut registry, Box::new(tools::audio::AudioTool::default()));
        register_boxed(&mut registry, Box::new(tools::media::MediaTool::default()));
        register_boxed(
            &mut registry,
            Box::new(tools::beca_mod::BecaModTool::default()),
        );
    }
    if cfg.mcp.enabled {
        mcp::spawn_servers(&cfg.mcp, &registry);
    }
    registry
}

fn register_boxed(registry: &mut ToolRegistry, tool: Box<dyn Tool>) {
    if let Err(error) = registry.register_boxed(tool) {
        eprintln!("[agent] tool registration failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beca_core::config::{AiMemoryConfig, AiSkillsConfig, AiToolsConfig};

    fn names(cfg: &AiModuleConfig) -> Vec<String> {
        registry_from_config(cfg)
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect()
    }

    #[test]
    fn registry_respects_toggles() {
        let cfg = AiModuleConfig {
            tools: AiToolsConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(registry_from_config(&cfg).definitions().is_empty());

        let cfg = AiModuleConfig {
            tools: AiToolsConfig {
                shell_enabled: false,
                shell_sessions_enabled: false,
                patch_enabled: false,
                web_enabled: false,
                subagent_enabled: false,
                desktop_enabled: false,
                ..Default::default()
            },
            memory: AiMemoryConfig {
                enabled: false,
                ..Default::default()
            },
            skills: AiSkillsConfig {
                enabled: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let names = names(&cfg);
        assert!(names.contains(&"fs_read".to_string()));
        assert!(names.contains(&"fs_write".to_string()));
        assert!(names.contains(&"question".to_string()));
        assert!(!names.contains(&"shell".to_string()));
        assert!(!names.contains(&"shell_session".to_string()));
        assert!(!names.contains(&"fs_patch".to_string()));
        assert!(!names.contains(&"web_fetch".to_string()));
        assert!(!names.contains(&"subagent".to_string()));
        assert!(!names.contains(&"memory".to_string()));
        assert!(!names.contains(&"skill".to_string()));
        for hidden in [
            "beca_notify",
            "beca_clipboard",
            "beca_audio",
            "beca_media",
            "beca_mod",
        ] {
            assert!(!names.contains(&hidden.to_string()), "unexpected {hidden}");
        }
    }

    #[test]
    fn default_registry_exposes_new_tools() {
        let names = names(&AiModuleConfig::default());
        for expected in [
            "fs_patch",
            "shell",
            "shell_session",
            "web_fetch",
            "web_search",
            "question",
            "memory",
            "skill",
            "subagent",
            "beca_notify",
            "beca_clipboard",
            "beca_audio",
            "beca_media",
            "beca_mod",
        ] {
            assert!(names.contains(&expected.to_string()), "missing {expected}");
        }
    }

    #[test]
    fn disabled_tools_config_filters_registry() {
        let cfg = AiModuleConfig {
            tools: AiToolsConfig {
                disabled_tools: vec!["shell".into(), "beca_mod".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let names = names(&cfg);
        assert!(!names.contains(&"shell".to_string()));
        assert!(!names.contains(&"beca_mod".to_string()));
        assert!(names.contains(&"beca_notify".to_string()));
    }
}

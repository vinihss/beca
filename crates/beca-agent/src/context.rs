use crate::memory::MemoryStore;
use crate::skills::SkillStore;

/// Instrução de formato para respostas faladas (equivalente ao antigo
/// `SPEECH_SUFFIX` da voz). Anexada apenas ao system prompt da execução de voz,
/// nunca ao conteúdo gravado no histórico nem ao chat.
pub const VOICE_SPEECH_HINT: &str = "You are speaking with the user via voice (the text will be synthesized and played aloud). Answer in Brazilian Portuguese. Use short, direct sentences, no more than one or two breaths each. No markdown, no lists, no asterisks, no code, no emoji. Do not repeat the question. Prefer two or three sentences.";

/// Monta o system prompt com contexto dinâmico: memória persistente (entradas
/// mais recentes) e catálogo de skills configuradas.
pub fn system_prompt_with_context(cfg: &beca_core::config::AiModuleConfig) -> String {
    system_prompt_for_input(cfg, false)
}

/// Monta o system prompt para uma entrada de texto ou de voz. Quando
/// `voice == true`, anexa [`VOICE_SPEECH_HINT`] ao fim do prompt já composto
/// com memória e skills; a dica não entra no histórico de mensagens.
pub fn system_prompt_for_input(cfg: &beca_core::config::AiModuleConfig, voice: bool) -> String {
    let mut prompt = cfg.system_prompt.trim_end().to_string();

    if cfg.memory.enabled {
        let store = MemoryStore::from_config(&cfg.memory);
        match store.recent() {
            Ok(entries) if !entries.is_empty() => {
                prompt.push_str("\n\n## Memória persistente\n");
                prompt.push_str(
                    "Fatos que você deve lembrar (use `memory` action=add/search/list/remove para gerenciar):\n",
                );
                for entry in entries {
                    prompt.push_str(&format!("- [#{}] {}\n", entry.id, entry.content));
                }
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("[agent] memory read failed: {error}");
            }
        }
    }

    if cfg.skills.enabled {
        let store = SkillStore::from_config(&cfg.skills);
        let catalog = store.catalog();
        if !catalog.is_empty() {
            prompt.push_str("\n\n## Skills disponíveis\n");
            prompt
                .push_str("Playbooks sob demanda; carregue com `skill` action=load name=<nome>:\n");
            for (name, description) in catalog {
                if description.trim().is_empty() {
                    prompt.push_str(&format!("- {name}\n"));
                } else {
                    prompt.push_str(&format!("- {name}: {}\n", description.trim()));
                }
            }
        }
    }

    if voice {
        prompt.push_str("\n\n");
        prompt.push_str(VOICE_SPEECH_HINT);
    }

    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_memory_and_skills(dir: &std::path::Path) -> beca_core::config::AiModuleConfig {
        let memory_path = dir.join("memory.json");
        let memory = MemoryStore::with_path(memory_path.clone(), 10, 5);
        memory.add("usa opencode").unwrap();

        let skills_dir = dir.join("skills");
        let skill_dir = skills_dir.join("review");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: review\ndescription: Revisa código\n---\nfaça a revisão",
        )
        .unwrap();

        beca_core::config::AiModuleConfig {
            system_prompt: "Você é o assistente.".into(),
            memory: beca_core::config::AiMemoryConfig {
                file: memory_path.to_string_lossy().into_owned(),
                ..Default::default()
            },
            skills: beca_core::config::AiSkillsConfig {
                dirs: vec![skills_dir.to_string_lossy().into_owned()],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn injects_memory_and_skill_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config_with_memory_and_skills(dir.path());
        let prompt = system_prompt_with_context(&cfg);
        assert!(prompt.contains("Você é o assistente."));
        assert!(prompt.contains("[#1] usa opencode"));
        assert!(prompt.contains("- review: Revisa código"));
        assert!(!prompt.contains(VOICE_SPEECH_HINT));
    }

    #[test]
    fn voice_hint_is_appended_only_for_voice_and_keeps_context() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config_with_memory_and_skills(dir.path());
        let text = system_prompt_for_input(&cfg, false);
        let voice = system_prompt_for_input(&cfg, true);
        assert_eq!(text, system_prompt_with_context(&cfg));
        assert!(!text.contains(VOICE_SPEECH_HINT));
        assert!(voice.starts_with(&text));
        assert!(voice.ends_with(VOICE_SPEECH_HINT));
        assert!(voice.contains("[#1] usa opencode"));
        assert!(voice.contains("- review: Revisa código"));
    }
}

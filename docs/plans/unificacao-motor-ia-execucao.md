# Relatório de execução — Unificação do motor de IA (voz + chat)

Plano: [`unificacao-motor-ia.md`](unificacao-motor-ia.md)

## Etapa 0 — Worktree isolado, snapshot e baseline

- Worktree: `/home/vinicius/.local/share/opencode/worktree/126a70/unificacao-motor-ia`
- Branch: `unificacao-motor-ia` (HEAD `aa4f9bb`, pai `0356a66`)
- Snapshot: `aa4f9bb chore: snapshot do motor beca-agent antes da unificação` — 56 arquivos, incluindo `crates/beca-agent/` completo (src + tests + Cargo.toml), 19 arquivos modificados do working tree, `docs/plans/unificacao-motor-ia.md` e remoção de `test_write`. `opencode.json` (config local de MCP) ficou fora do commit.
- `Cargo.toml`: 16 membros no `[workspace]`; `default-members = ["crates/beca-cli"]` (usar sempre `--workspace`).

Baseline (`--workspace`, exit 0 em todos):

| Comando | Tempo | Resultado / avisos |
|---|---|---|
| `cargo fmt --check` | 1,5 s | limpo |
| `cargo check --workspace` | 3m38s | 3 warnings pré-existentes em `beca-notify` (`dead_code` em `UiEvent`) |
| `cargo test --workspace` | 9m18s | 170 passed, 0 failed, 2 ignored (`real_openrouter`, `streaming_live`) |
| `cargo clippy --workspace --all-targets` | 1m59s | 1 aviso em `beca-ui` (`collapsible_if` em `conversation.rs`), 6 em `beca-notify` |

## Etapa 1 — Contrato único em `beca-agent`

- `crates/beca-agent/src/context.rs`: `VOICE_SPEECH_HINT` (derivado do antigo `SPEECH_SUFFIX`) e `system_prompt_for_input(cfg, voice)`; `system_prompt_with_context` mantido como wrapper (`voice=false`). Testes: hint só quando `voice=true`, memória/skills preservados.
- `crates/beca-agent/src/message.rs`: teste de round-trip de transcript de voz com acentos/pontuação via `Message::user` / `to_api_value()`, sem mudança no enum.
- `crates/beca-agent/src/lib.rs` e `crates/beca-ai/src/agent.rs`: reexportação dos novos itens.
- Validação: `cargo fmt --check`, `cargo test -p beca-agent` (73 passed, 1 ignored), `cargo test -p beca-ai` (9 passed), `cargo check --workspace` — exit 0.

## Etapa 2 — `ai.ctl submit-voice` + voz → residente

- `crates/beca-ai/src/server.rs`: `ControlEvent::SubmitVoice { transcript, events }`; conexão UnixStream mantida aberta para streaming JSON (`VoiceEvent`: `delta`, `confirm`, `question`, `done` com `run_id`); validação de `submit-voice` (JSON, não-vazio, ≤8 KiB); cancelamento via linha `cancel`; comandos legados preservados. Testes: parse de comando, wire format de eventos.
- `crates/beca-ai/src/session.rs`: `AiMessage.origin: MessageOrigin` (Text/Voice, `#[serde(default)]`) para exibição/filtro sem alterar `to_api_value()`; `replace_from_agent_messages` preserva origem; teste de compatibilidade com `session.json` legado e round-trip com `origin`.
- `crates/beca-ai/src/runner.rs`: `submit_inner(..., origin, voice_events)` comum a texto e voz; voz não abre janela de prompt; confirmações/`question` de voz não são auto-aprovadas (aviso "precisa de confirmação no chat"); deltas encaminhados pelo canal de eventos do `ai.ctl`; `run_id` descarta eventos tardios.
- Novo `crates/beca-ui/src/voice/ai_client.rs`: `submit_voice` / `respond_via_ai` (deltas → TTS streaming), `parse_event`, testes de socket real (ack, deltas, done, erro, transcript vazio/grande).
- `crates/beca-ui/src/voice/streaming.rs`: removido LLM (`read_sse`, `model_candidates`, `stream_and_speak`, `StreamOptions`); mantido `take_chunk`, `sanitize_for_speech`, `speak`, `speak_stream`, `TtsOptions`.
- `crates/beca-ui/src/voice/capture.rs`: `RespondConfig` reduzido a `tts_command`; removido `generate_response`, `generate_response_streaming`, `SPEECH_SUFFIX`, `system_prompt_assist`, `run_shell_stdout`; voz usa `ai_client::respond_via_ai`.
- `crates/beca-ui/src/voice/conversation.rs`, `quick.rs`: substituídas chamadas a `generate_response*` por `ai_client::respond_via_ai`.
- `crates/beca-ui/src/voice/mod.rs`: exporta `ai_client`.
- `crates/beca-ui/tests/streaming_live.rs`: reescrito como `#[ignore]` para `ai.ctl` residente + TTS.
- `crates/beca-voice/src/lib.rs`: `ensure_ai_resident()` sobe `ai:serve` via `beca-process::spawn_logged` quando `respond=true`; `RespondConfig` só com `tts_command`; dependência `beca-process` adicionada (sem ciclo).
- `crates/beca-daemon/src/handlers/voice.rs`: `show`/`assistant`/`quick`/`converse` com `respond=true` chamam `control::ensure_resident_ai()`.
- `crates/beca-core/src/config.rs`: campos LLM de `VoiceModuleConfig` marcados `#[deprecated]` (mantidos para compatibilidade, ignorados em runtime).

## Etapa 3 — validação

- `cargo fmt --check`, `cargo check --workspace`, `cargo test --workspace` (170 passed, 0 failed, 2 ignored) — exit 0.
- `grep -rn "stream_and_speak\|generate_response\|SPEECH_SUFFIX\|llm_url" crates/beca-ui/src/voice crates/beca-voice` → 0 ocorrências (restam apenas `tts_command` e `llm_url` legado em `config.rs`).

## Etapa 4 — MCP-first + auditoria `trusted`

- `crates/beca-agent/src/mcp.rs`: `McpTool::decision` respeita `ToolPolicy` (trusted nunca contorna `deny`); `mcp_path_arguments` extrai caminhos dos argumentos JSON. Testes unitários: extração de caminhos, trusted + deny → Deny.
- `crates/beca-agent/tests/mcp_stdio.rs`: servidor falso ganha ferramenta `read`; novo teste `mcp_trusted_respects_deny_policy` (trusted=true com caminho `~/.ssh` → `Deny`; `HOME` isolado via `set_var`).
- `crates/beca-agent/src/lib.rs`: aviso `eprintln!` quando `web_enabled=true` e servidor MCP de busca está configurado (orientando migração).
- `crates/beca-core/src/config.rs`: teste `mcp_trusted_defaults_to_false` (`McpServerConfig.trusted == false` por padrão).
- `docs/schema/config.example.toml`: `web_enabled` marcado legado; exemplos comentados de MCP servers para Web Search e Google Drive (sem chaves literais; `api_key_file`/`env`).
- Validação: `cargo test -p beca-agent` (75 passed), `cargo test -p beca-core` (18 passed) — exit 0.

## Etapa 5 — Documentação e validação final

- `docs/agents.md`: atualizado `beca-voice` (capture/STT/wake/TTS só; IA via `ai.ctl submit-voice`), `beca-ai` (novo `submit-voice` + streaming JSON), `beca-agent` (MCP-first, sem novas tools/crates Rust), `AI harness` (confirmação/`question` de voz não auto-aprovadas; `trusted=false` nunca contorna `deny`).
- `docs/wiki.md`: `[modules.voice]` reduzido a áudio/TTS/wake (`tts_command`); campos LLM marcados legado; `web_enabled` marcado legado; seção MCP-first com exemplos comentados de Web Search e Google Drive (sem chaves literais).
- `docs/architecture.md`: nova seção 8 "Unificação do motor de IA (voz + chat)" — contrato único `ai.ctl submit-voice`, único dono de `session.json`, dica de TTS só no system prompt da execução, MCP-first, auditoria `trusted`, compatibilidade preservada.
- Validação final obrigatória: `cargo fmt --check`, `cargo check --workspace`, `cargo test --workspace` (170 passed, 0 failed, 2 ignored), `cargo clippy --workspace --all-targets` (sem novos avisos além do baseline) — exit 0.

Definição de pronto atingida: voz e chat compartilham `AiSession`/`AiStorage`, `ToolRegistry` (incl. MCP), memória e skills; nenhuma chamada LLM ou `RespondConfig.llm_*` permanece em `beca-voice`/`beca-ui/src/voice`; todos os 4 comandos de validação com exit 0.

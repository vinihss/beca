# Plano técnico — Unificação do motor de IA (voz + chat)

> **Estado:** proposta aprovada para implementação (documento de planejamento; nenhum código alterado por este arquivo).
> **Data da análise:** 23–24/12/2026 · **Baseline:** working tree sobre `0356a66` (`improvements`, 19/12/2026).
> **Pedido original (transcrição):** *"Unificar o motor de IA para que tanto a voz quanto o chat usem a mesma entrada, contexto e memória, sem criar módulos customizados em Rust para cada funcionalidade (como Web Search, Google Drive, etc.), mas sim utilizando plugins ou servidores MCP padronizados que o OpenCode já suporta de forma unificada."*
> **Escopo:** unificar a entrada de linguagem natural, o histórico (`session.json`), a memória persistente, as skills e o registro de ferramentas/MCP entre `beca-ai` (chat) e `beca-voice` (voz), sem criar crates nem módulos Rust por capacidade externa.
> **Fora de escopo:** redesenho visual, troca de provedor de STT/TTS, migração do daemon para outros transportes, implementação de servidores MCP de terceiros.

---

## 1. Objetivo e invariantes

1. **Uma única entrada de IA:** transcript de voz e texto digitado viram `Message::user` no mesmo `Agent` / `AiSession`, com o mesmo `ToolRegistry`, `ToolPolicy`, memória, skills e MCPs.
2. **Um único dono do estado:** apenas o residente `beca-ai` carrega e grava `$XDG_STATE_HOME/beca/ai/session.json` (`AiStorage::save`) e `memory.json`; a voz não mantém histórico nem chave de API própria.
3. **Extensibilidade por MCP:** novas integrações (Web Search, Google Drive, etc.) entram por `[modules.ai.mcp.servers.<nome>]` → `mcp_<server>_<tool>`, não por novo código Rust nem por nova crate.
4. **Voz continua responsiva:** a voz mantém captura/STT/wake e sintetiza TTS em streaming a partir dos deltas recebidos do residente; nenhuma chamada LLM bloqueia a thread de captura.
5. **Compatibilidade preservada:** formato de fio do daemon (`Request` em `crates/beca-daemon/src/protocol.rs`), comandos textuais atuais de `ai.ctl` e `voice.ctl`, e formato legado de `session.json` (`AiRole::deserialize`) continuam válidos.
6. **Sem segredos no código/docs:** chaves seguem `api_key` / `api_key_env` / `api_key_file` em `[modules.ai]`; nenhuma chave é gravada em `config.example.toml`, planos ou logs.

---

## 2. Estado atual (caminhos e símbolos reais verificados)

### 2.1 Working tree e risco imediato

`git status --short` sobre `0356a66` apresenta **21 arquivos modificados + `crates/beca-agent/` não rastreado** (e `D test_write`):

- `Cargo.toml`, `Cargo.lock`, `crates/beca-agent/*` (nova crate, **somente no working tree**), `crates/beca-ai/{Cargo.toml,src/agent.rs,src/runner.rs,src/session.rs}`, `crates/beca-core/{Cargo.toml,src/config.rs}`, `crates/beca-ui/{src/voice/capture.rs,src/voice/streaming.rs,tests/streaming_live.rs,ui/ai/ai_history_window.slint,ui/ai/ai_types.slint,ui/library.slint}`, `crates/beca-voice/src/lib.rs`, `docs/{agents.md,schema/config.example.toml,wiki.md}`, `D test_write`.
- **Risco máximo:** qualquer `git clean`, troca de branch ou worktree feito sem antes commitar `crates/beca-agent/` destrói o motor novo. A Etapa 0 existe para isso.

### 2.2 Chat (único motor completo hoje)

| Caminho | Papel / símbolos |
|---|---|
| `crates/beca-agent/Cargo.toml`, `src/lib.rs` | Crate sem Slint; `registry_from_config(&AiModuleConfig) -> ToolRegistry`; reexporta `Agent`, `AgentEvent`, `AgentOutcome`, `AgentHooks`, `LoopLimits`, `Message`, `ToolPolicy`, `HttpBackend`, `ProviderConfig`, `Turn`, `ToolRegistry`, `system_prompt_with_context`. |
| `crates/beca-agent/src/message.rs` | `enum Message { System, User, Assistant{content, tool_calls}, Tool{tool_call_id, content, is_error} }`; `Message::user()`, `to_api_value()`. |
| `crates/beca-agent/src/agent.rs` | `Agent::run_with_hooks(&self, messages: &mut Vec<Message>, cancel: &AtomicBool, hooks: &mut dyn AgentHooks, depth: usize) -> Result<AgentOutcome, String>`; `AgentEvent::{Delta,ToolStarted,ToolFinished,ToolNeedsConfirmation}`; `run_with_callbacks` (aprovador + `asker`). |
| `crates/beca-agent/src/provider.rs`, `context.rs` | `ChatBackend::stream_turn`, `HttpBackend` (SSE OpenAI-compatible + fallback de modelos antes do primeiro delta); `system_prompt_with_context` injeta memória recente e catálogo de skills. |
| `crates/beca-agent/src/mcp.rs`, `policy.rs`, `registry.rs` | Cliente JSON-RPC 2.0 stdio (`McpConnection::connect`, `initialize`/`notifications/initialized`, `tools/list`, `tools/call`), `McpTool` exposto como `mcp_<server>_<tool>`, `spawn_servers` em background; `ToolPolicy::{Allow,Ask,Deny}` (`$HOME` livre, fora/`ask`/`sudo` pede confirmação, `deny` vence); `trusted=false` ⇒ `Decision::Ask`. |
| `crates/beca-agent/src/tools/*` | `fs_*`, `fs_patch`, `shell`, `shell_session`, `web_fetch`, `web_search` (Firecrawl/Brave/Tavily/SearXNG/DDG), `question`, `memory`, `skill`, `subagent`, `beca_*` (desktop). |
| `crates/beca-agent/tests/` | `http_tool_loop.rs`, `mcp_stdio.rs` (servidor Python falso; testa `trusted=false`), `model_fallback.rs`, `question_loop.rs`, `subagent_loop.rs`, `real_openrouter.rs` (`#[ignore]`, rede + chave). |
| `crates/beca-ai/src/runner.rs` | `run(resident: bool)`; `SharedState` (sessão, `storage`, `config`, `registry`, `limits`, `cancel`, `streaming`, `run_id`, `confirm_responder`, `question_responder`, `live_tools`, `tx`); `StreamEvent`; `submit(...)`, `cancel(...)`, `new_session(...)`; **único gravador de `session.json`** (`shared.storage.save`). |
| `crates/beca-ai/src/session.rs` | `AiSession`, `AiMessage`, `AiRole`, `AiStorage::{load,load_or_new,save,archive}`, `ai_state_dir()`; `api_messages(&system_prompt, max_messages)`, `replace_from_agent_messages`, `to_agent_message`. |
| `crates/beca-ai/src/server.rs`, `lib.rs` | `control_socket_path()` → `$XDG_RUNTIME_DIR/beca/ai.ctl` (fallback `config_dir/ai.ctl`); `AiServer::serve` aceita linhas de texto: `show`, `hide`, `toggle`, `new-session`, `cancel`, `quit`, `status`; `ControlEvent::{NewSession,Cancel}`. |
| `crates/beca-ai/src/agent.rs` | `backend_from_config`, `limits_from_config` a partir de `[modules.ai]`. |

### 2.3 Voz (pipeline LLM paralelo e isolado)

| Caminho | Papel / símbolos |
|---|---|
| `crates/beca-voice/src/lib.rs` | `serve()` (`voice.ctl` + wake listener + prewarm Slint), `dispatch(...)` (`serve`, `show`, `assistant`, `quick`, `converse`, `wake`, `transcribe`), `run_voice_session`, `run_quick_session`, `run_converse_session`, `run_wake_reply_session`; monta `beca_ui::voice::RespondConfig` **5 vezes** (`run_voice_session`, `run_quick_session`, `run_converse_session`, `run_wake_reply_session`, `dispatch("transcribe")`). |
| `crates/beca-ui/src/voice/capture.rs` | `RespondConfig { respond_command, tts_command, respond_stream, llm_url, llm_model, fallback_models }`; `generate_response` (usa `respond_command` ou `q-rs` + `q-context_builder assist`), `generate_response_streaming`, `SPEECH_SUFFIX` / `system_prompt_assist`, `speak_response`, `run_configured` (chama `generate_response_streaming` em `respond_stream` e `generate_response` + `speak_response` no caminho não-streaming). |
| `crates/beca-ui/src/voice/streaming.rs` | `StreamOptions`, `stream_and_speak` (SSE próprio via `read_sse`, fallback de modelos, `spawn_tts_worker`), `take_chunk`, `sanitize_for_speech`, `speak`, helpers de números/abreviações. `stream_and_speak` referenciado 5×: `capture.rs:535`, `streaming.rs` (teste), `streaming_live.rs`, mais chamadas indiretas em `quick.rs` e `conversation.rs`. |
| `crates/beca-ui/src/voice/conversation.rs` | `run_conversation`, `run_wake_reply`, `converse_ctl_path()` → `$XDG_RUNTIME_DIR/beca/converse.ctl`; chama `capture::generate_response_streaming` em 2 pontos (orb e wake reply). |
| `crates/beca-ui/src/voice/quick.rs` | `run_quick` (`quick.ctl`); escolhe `generate_response_streaming` ou `generate_response` + `speak_response`. |
| `crates/beca-ui/src/voice/wake.rs` | `spawn_wake_listener`, `WakeOptions`, `WakeEvent`, `match_wake_phrase` (fica intacto: é áudio, não IA). |
| `crates/beca-ui/tests/streaming_live.rs` | Teste `#[ignore]` do pipeline antigo `stream_and_speak` (q-rs + daemon de voz). |

**Síntese do diagnóstico:** hoje o chat tem histórico persistente, memória, skills, tools/policy, MCP e confirmação/interação via UI; a voz chama o LLM direto (SSE `read_sse` ou `respond_command`/`q-rs` + `SPEECH_SUFFIX`) **sem histórico, sem memória, sem tools, sem MCP**. A configuração é duplicada em `[modules.voice]` (`llm_url`, `llm_model`, `fallback_models`, `respond_command`, `respond_stream`) vs `[modules.ai]` (`url`, `model`, `fallback_models`, `api_key*`), e os sockets são separados (`ai.ctl`, `voice.ctl`, `converse.ctl`, `quick.ctl`). `respond_command` aparece em `config.rs`, `capture.rs` e `beca-voice/src/lib.rs`; `stream_and_speak` em `capture.rs`, `streaming.rs` e `streaming_live.rs`.

### 2.4 Daemon e config

- `crates/beca-daemon/src/control.rs`: `ensure_resident_ai()` / `ai_ctl_alive()` / `send_ai_control()` já sabem subir `ai:serve` e esperar `ai.ctl`; `ensure_resident_voice()` faz o mesmo para `voice.ctl`. `spawn_local_mod` usa `beca mod --local <target>` com `BECA_NO_DAEMON=1`. **Atenção ao grafo de dependências:** `beca-daemon` depende de `beca-ai` e `beca-voice`; portanto `beca-voice` **não pode** depender de `beca-daemon` (ciclo).
- `crates/beca-daemon/src/handlers/ai.rs` e `handlers/voice.rs`: handlers `ai:*` e `voice:*`; `voice:wake` usa `send_voice_control_read`.
- `crates/beca-core/src/config.rs`: `VoiceModuleConfig` (linhas ~343–369), `AiModuleConfig` (~416–437), `AiToolsConfig`, `AiMemoryConfig`, `AiSkillsConfig`, `AiMcpConfig`, `McpServerConfig` (`trusted: bool` default `false`), `set_voice_wake_enabled_in`, `set_ai_tool_enabled_in`.
- `docs/schema/config.example.toml`, `docs/agents.md`, `docs/wiki.md`: documentação atual a sincronizar na Etapa 5.

---

## 3. Decisões em aberto e recomendação

### D1 — Mecanismo: voz via `ai.ctl` no residente `beca-ai` (RECOMENDADO)

| Alternativa | Prós | Contras |
|---|---|---|
| **A. `beca-voice` envia transcript ao residente `beca-ai` via `ai.ctl`; voz retém só captura + TTS** | `AiStorage` tem **um único escritor** (`beca-ai/src/runner.rs`); reusa `Agent`, `ToolRegistry` com toggles em runtime, `ToolPolicy`, `AgentHooks` de confirmação/`question`, memória, skills e conexões MCP de fundo já abertas; `ensure_resident_ai()`/`ai:serve` já existem; histórico voz↔chat é o mesmo arquivo sem lock distribuído | 1 hop Unix socket + espera do residente (mitigado por auto-spawn e streaming incremental) |
| B. Embutir `beca-agent` dentro do processo de voz | Sem IPC | Duplica `AiStorage`/`session.json` (corrupção por dois writable), duplica registry/MCP/conexões e exige reimplementar confirmação/`question` fora do Slint event loop do `beca-ai`; `beca-voice` teria de depender de `beca-agent` + policy + chave de API |

**Recomendação: A.** A propriedade de `session.json` e a interação humana (`Permitir/Negar`, `question`) são decididas no loop de eventos Slint do `beca-ai`; dividir o motor criaria duas fontes de verdade. O custo de latência é compensado porque o residente já está quente (MCPs conectados em background) e porque os deltas voltam em streaming para o TTS.

### D2 — Destino das tools nativas: MCP-first com depreciação incremental (RECOMENDADO)

- **Manter nativas** as capacidades de sistema/segurança que dependem de `ToolPolicy`, do loop Slint ou do runtime Beca: `fs_*`, `fs_patch`, `shell`, `shell_session`, `question`, `memory`, `skill`, `subagent`, `beca_*` (desktop) — não existem servidores MCP padronizados para elas e a política de `$HOME`/`deny`/`ask` é o limite de segurança do shell.
- **Migrar para MCP, sem introduzir módulos Rust por funcionalidade:** Web Search/Web Fetch e futuras integrações (ex.: Google Drive) passam a ser servidores stdio configurados em `[modules.ai.mcp.servers.<nome>]` e expostos como `mcp_<server>_<tool>`.
- **Depreciação em 2 fases:** (1) adicionar ao `config.example.toml` e `docs/wiki.md` exemplos de servidores MCP para busca; marcar `web_enabled` como legado em comentário, sem remover ainda (evita quebrar usuários sem servidor MCP configurado); (2) após validação, desligar `web_enabled` por padrão ou removê-lo com aviso de migração. Nenhuma nova tool Rust para capacidade externa.
- **Auditoria `trusted`:** `McpTool::decision` retorna `Allow` se `trusted=true` e `Ask` caso contrário (`crates/beca-agent/src/mcp.rs:323-333`). `McpServerConfig::default()` já é `trusted=false`. Recommendation: manter `trusted=false` como padrão em todos os exemplos, documentar o risco de `trusted=true` (subprocesso arbitrário + chamada sem confirmação), e exigir confirmação explícita para qualquer servidor que receba `env` com credenciais — **nunca** inserir chaves literais no example.

### D3 — Contrato do transcript e dica de TTS (RECOMENDADO)

- O transcript entra **verbatim** como `Message::user(transcript)` no mesmo `AiSession` (via `submit()` de `beca-ai/src/runner.rs`), preservando histórico idêntico ao chat.
- A instrução de voz (equivalente a `SPEECH_SUFFIX` em `capture.rs:543`: português do Brasil, frases curtas, sem markdown/listas/código/emoji) é anexada **somente ao system prompt daquela execução**, não ao conteúdo gravado na mensagem do usuário, nem à configuração global. Assim o chat não fica com viés de TTS e a transcrição permanece fiel ao que o usuário disse.
- Opcionalmente, `AiMessage` ganha um campo `#[serde(default)] pub origin: MessageOrigin` (`Text | Voice`) para exibição/filtro na UI, **sem alterar `to_api_value()`** (o payload OpenAI-compatible continua idêntico).

### D4 — Sockets e ciclo de vida (RECOMENDADO)

- `ai.ctl`: passa a aceitar comandos textuais legados **e** o novo comando estruturado `submit-voice` (JSON em uma linha), com resposta em streaming de linhas JSON.
- `voice.ctl`, `converse.ctl`, `quick.ctl`: permanecem para captura, UI, wake e TTS; **deixam de conter chamada LLM**.
- `beca mod voice:*` não dispara mais `q-rs`/`respond_command`; quando `respond=true`, garante o residente `ai:serve` antes de submeter.

---

## 4. Etapas detalhadas (file-by-file)

### Etapa 0 — Worktree isolado, snapshot do estado atual e baseline

**Dependências:** nenhuma. **Risco: ALTO** (perda de `crates/beca-agent/` não rastreado e dos 21 arquivos modificados).

**Ações (Coordinator / Git — não executar neste documento):**
1. Criar worktree isolado a partir de `0356a66` e replicar o working tree modificado para ele, **incluindo `crates/beca-agent/` completo** (`src/`, `tests/`, `Cargo.toml`) e a exclusão de `test_write`.
2. Commitar o snapshot antes de qualquer edição (`chore: snapshot do motor beca-agent antes da unificação`), preservando `Cargo.lock` coerente com os 16 membros do `[workspace]`.
3. Registrar baseline no relatório de execução:
   ```bash
   cargo fmt --check
   cargo check --workspace
   cargo test --workspace
   cargo clippy --workspace --all-targets
   ```
   Nota: `default-members = ["crates/beca-cli"]` — **sempre usar `--workspace`**. `real_openrouter.rs` e `streaming_live.rs` são `#[ignore]` (não rodam no `cargo test --workspace` padrão).

**Critérios de aceite:** `crates/beca-agent/{Cargo.toml,src/*,tests/*}` versionado; `cargo test --workspace` e `cargo fmt --check` com exit 0; baseline de tempo/avisos registrado.

---

### Etapa 1 — Contrato único em `beca-agent`: transcript → `Message::user` com dica de formato TTS

**Dependência:** Etapa 0. **Risco: MÉDIO.**

| Arquivo | Mudança precisa |
|---|---|
| `crates/beca-agent/src/context.rs` | Adicionar `pub const VOICE_SPEECH_HINT: &str` (texto derivado de `SPEECH_SUFFIX`) e `pub fn system_prompt_with_context_and_voice(cfg: &AiModuleConfig, voice_hint: bool) -> String` (ou parâmetro opcional em `system_prompt_with_context`, mantendo wrapper de compatibilidade). Quando `voice_hint=true`, anexa `VOICE_SPEECH_HINT` ao fim do prompt já composto com memória e skills. Unitário: hint presente só quando `true`; memória/skills permanecem. |
| `crates/beca-agent/src/message.rs` | **Sem mudança de enum**: `Message::user(transcript)` é o contrato único. Adicionar unitário de round-trip `to_api_value()` com transcript de voz (inclui acentos/pontuação). |
| `crates/beca-agent/src/lib.rs` | Reexportar `VOICE_SPEECH_HINT` e a nova função de prompt, se adicionada. |
| `crates/beca-ai/src/agent.rs` | Reexportar os novos itens de `beca_agent` usados pelo runner. |

**Contrato recomendado:**
```rust
// crates/beca-agent/src/context.rs
pub const VOICE_SPEECH_HINT: &str = "Respond in Brazilian Portuguese. Short, direct sentences ...";
pub fn system_prompt_with_context(cfg: &AiModuleConfig) -> String; // inalterado (compatibilidade)
pub fn system_prompt_for_input(cfg: &AiModuleConfig, voice: bool) -> String;
```
```rust
// crates/beca-ai/src/runner.rs (Etapa 2)
shared.session.push(AiMessage::user(transcript), max_messages); // idêntico ao chat
let system_prompt = system_prompt_for_input(&shared.config, /* voice */ true);
```

**Validação:** `cargo test -p beca-agent`, `cargo test -p beca-ai`, `cargo check --workspace`. Aceite: prompt de voz contém memória + skills + `VOICE_SPEECH_HINT`; `Message::user` do transcript_serializa igual ao chat; nenhum texto de dica vaza para `session.json`.

---

### Etapa 2 — Estender `ai.ctl` com `submit-voice` + deltas/erro; voz envia transcript ao residente

**Dependência:** Etapa 1. **Risco: ALTO** (único escritor de `session.json`; concorrência com streaming de chat; confirmações e `question` precisam de resposta da UI).

| Arquivo | Mudança precisa |
|---|---|
| `crates/beca-ai/src/server.rs` | Estender `ControlEvent`: `NewSession`, `Cancel`, **`SubmitVoice { transcript: String }`**. Em `handle_client`, manter os comandos atuais e reconhecer linha iniciada por `submit-voice ` (JSON: `{"transcript":"..."}`) → validar UTF-8/não-vazio, limitar tamanho (ex.: 8 KiB) e enviar `ControlEvent::SubmitVoice`. Responder `ok` imediato ou devolver `err <motivo>` na mesma conexão; eventos de streaming saem pelo canal de eventos (abaixo). $^1$ |
| `crates/beca-ai/src/runner.rs` | Refatorar `submit(state, prompt, history, text)` para `submit_inner(..., origin: InputOrigin)` comum a texto e voz: mesmo `shared.streaming` guard, mesmo `session.push(AiMessage::user(...))`, `storage.save`, `api_messages(&system_prompt_for_input(&cfg, origin.is_voice()), max_messages)`, `Agent::run_with_callbacks` e `StreamEvent::{Delta,Tool*,ConfirmRequest,QuestionRequest,Done}`. `ControlEvent::SubmitVoice` no `control_pump` invoca `submit_inner` com `voice=true` (via `slint::invoke_from_event_loop` como `NewSession`/`Cancel`), **sem abrir a janela de prompt** (a voz tem sua própria UI). Adicionar `StreamEvent` / canal de saída para o cliente `ai.ctl`: linhas JSON `{"event":"delta","text":...}`, `{"event":"confirm",...}`, `{"event":"question",...}`, `{"event":"done","content":...,"error":...}` com `run_id` para descartar eventos tardios. |
| `crates/beca-ai/src/session.rs` | Opcional: `#[serde(default)] pub origin: MessageOrigin` em `AiMessage` para rotular mensagens como `Text`/`Voice` na UI sem afetar `to_api_value()`. Teste de compatibilidade com `session.json` sem o campo. |
| `crates/beca-ui/src/voice/capture.rs`, `conversation.rs`, `quick.rs` | Introduzir um cliente `AiControl` (novo módulo `crates/beca-ui/src/voice/ai_client.rs`, ver abaixo) usado no lugar de `generate_response*` / `stream_and_speak` para obter `Delta`/`Done`/`error`. Manter a UI de resposta (`VoiceView::set_response`) alimentada pelos deltas. |
| `crates/beca-voice/src/lib.rs` | Preparar `ensure_ai_resident()` para que cada sessão com `respond=true` (`run_voice_session`, `run_quick_session`, `run_converse_session`, `run_wake_reply_session`) aponte para o mesmo `ai.ctl`; remover montagem de `RespondConfig.llm_*` (concluído na Etapa 3). |

**Novo módulo `crates/beca-ui/src/voice/ai_client.rs` (contrato):**
```rust
pub enum AiVoiceEvent { Delta(String), Confirm { text: String }, Question { text: String }, Done { content: String, error: Option<String> } }
pub fn submit_voice(transcript: &str, cancel: &Arc<AtomicBool>, on_event: &dyn Fn(AiVoiceEvent)) -> Result<String, String>;
// conecta $XDG_RUNTIME_DIR/beca/ai.ctl, escreve "submit-voice {\"transcript\":...}\n",
// lê linhas JSON até "done"/EOF/erro; envia "cancel" em `cancel`; timeout de connect configurável.
```
Nota: a confirmação de tool (`Decision::Ask`) e `question` geradas por uma chamada de voz não têm UI de botões no orb; recomendação para Etapa 2: **por padrão negar confirmação não interativa** (`approver=false`) e responder `question` com `None` quando a origem é voz, registrando `err` curto no canal de voz ("precisa de confirmação no chat"), ou, em etapa posterior, exibir o texto de confirmação no orb com resposta por voz. Registrar esta limitação explicitamente como decisão de segurança (nunca auto-aprovar `Ask` sem consentimento).

$^1$ Detalhe de transporte: o socket atual é half-duplex por comando (`handle_client` lê 1 linha e responde). Para `submit-voice`, o mesmo `UnixStream` deve permanecer aberto enquanto o residente emite eventos de streaming, ou o cliente conecta um segundo canal de eventos; recomenda-se **manter a conexão e escrever linhas JSON no `writer` do `handle_client`** alimentado por um `mpsc` registrado no `runner` por `run_id`, preservando os comandos legados de linha única.

**Validação:** integração voz→`ai.ctl`→`session.json`→chat: (a) falar "qual a capital do Brasil?", (b) abrir chat e ver a pergunta e a resposta na mesma sessão, (c) perguntar por texto "e a minha pergunta anterior?" e conferir que o modelo vê o contexto da voz, (d) `cancel` interrompe o streaming sem gravar bolha vazia. Unitários: parsing/validação de `submit-voice`, `run_id` filtering, `origin` sem alterar payload.

---

### Etapa 3 — Remover o pipeline LLM da voz e garantir auto-spawn de `ai:serve`

**Dependência:** Etapa 2. **Risco: MÉDIO.**

| Arquivo | Mudança precisa |
|---|---|
| `crates/beca-ui/src/voice/streaming.rs` | **Remover** `read_sse`, `model_candidates` e a parte LLM de `stream_and_speak`; **manter/extrair** `take_chunk`, `sanitize_for_speech`, `speak`, `spawn_tts_worker`, `wordify_numbers`/abreviações (função pública nova: `pub fn speak_stream(rx: Receiver<String>, opts: &TtsOptions, cancel: &Arc<AtomicBool>)`). Renomear sugerido: `crates/beca-ui/src/voice/tts.rs` (ou manter `streaming.rs` reduzido, para diff menor). `StreamOptions` perde `llm_url`, `model`, `fallback_models`, `system_prompt`. |
| `crates/beca-ui/src/voice/capture.rs` | **Remover** `generate_response`, `generate_response_streaming`, `SPEECH_SUFFIX`, `system_prompt_assist` e os campos `respond_command`, `respond_stream`, `llm_url`, `llm_model`, `fallback_models` de `RespondConfig` (restantes: `tts_command`). `speak_response` permanece (TTS puro). `run_configured`, `run_capture_ui_with` passam a usar `ai_client::submit_voice` + worker TTS. |
| `crates/beca-ui/src/voice/conversation.rs`, `quick.rs` | Substituir as 4 chamadas a `capture::generate_response_streaming` / `generate_response` por `ai_client::submit_voice` com feed de deltas para `VoiceView` e para o worker TTS. |
| `crates/beca-ui/src/voice/mod.rs` | Exportar `ai_client` e ajustar `pub use capture::{...}` (remover símbolos extintos). |
| `crates/beca-ui/tests/streaming_live.rs` | Reescrever como teste `#[ignore]` do novo caminho `submit_voice` → `ai.ctl` → TTS (ou remover se coberto por smoke manual); **não deixar referência a `stream_and_speak`**. |
| `crates/beca-voice/src/lib.rs` | Remover os 5 blocos de `RespondConfig { llm_url, ... }`; adicionar `ensure_ai_resident()`: se `ai.ctl` não responde, spawn `beca mod --local ai:serve` com `BECA_NO_DAEMON=1` usando `beca-process::spawn_logged` (adicionar `beca-process` às dependências de `beca-voice` — **sem ciclo**), aguardando `ai.ctl` com timeout limitado (100 × 50 ms, igual a `ensure_resident_ai`). |
| `crates/beca-daemon/src/handlers/voice.rs` | Nos targets `show`, `assistant`, `quick`, `converse` com `respond=true`, chamar `control::ensure_resident_ai()` antes de encaminhar ao residente de voz (o daemon já depende de `beca-ai`, sem ciclo). |
| `crates/beca-daemon/src/control.rs` | Sem mudança obrigatória (`ensure_resident_ai` já existe); opcional: expor helper `ensure_ai_ready_for_voice()` que reusa o mesmo timeout. |
| `crates/beca-core/src/config.rs` | Marcar `respond_command`, `respond_stream`, `llm_url`, `llm_model`, `fallback_models` em `VoiceModuleConfig` como **deprecated** (atributos `#[deprecated]` ou mantidos só para desserialização tolerante de configs antigos, ignorados em runtime). Não remover campos ainda, para não quebrar `config.toml` existente. |

**Validação:** `cargo test --workspace`, `cargo clippy --workspace --all-targets`, smoke de voz/TTS com `ai:serve` parado (auto-spawn sobe) e com `ai:serve` já ativo; `grep -rn "stream_and_speak\|generate_response\|SPEECH_SUFFIX" crates/` retorna 0 ocorrências.

---

### Etapa 4 — MCP-first: Web Search/Drive via MCP, deprecar tools Rust equivalentes, auditar `trusted`

**Dependência:** Etapa 2 (registro único em `beca-ai`). **Risco: ALTO** (subprocessos MCP, política de permissões e confirmação).

| Arquivo | Mudança precisa |
|---|---|
| `docs/schema/config.example.toml` | Adicionar seções comentadas de exemplo em `[modules.ai.mcp.servers.<nome>]` para **Web Search** e **Google Drive** (comando/args/env via variáveis, `trusted = false`, `timeout_secs`); marcar `[modules.ai.tools] web_enabled` como legado com nota de migração para MCP. **Nenhuma chave literal.** |
| `crates/beca-core/src/config.rs` | Manter `AiMcpConfig`/`McpServerConfig` (já implementados) e `web_enabled` por compatibilidade; adicionar teste de que `trusted` default é `false` e que servidores desabilitados não entram no registro. |
| `crates/beca-agent/src/lib.rs` | `registry_from_config`: adicionar aviso `eprintln!` quando `web_enabled=true` e houver servidor MCP registrado para busca (orientando depreciação), **sem remover** as tools `web_fetch`/`web_search` nesta etapa. Ordem: MCP registra depois das nativas (`spawn_servers` em background, já existente). |
| `crates/beca-agent/src/mcp.rs` | Auditoria de `McpTool::decision`: `trusted` ⇒ `Allow`, senão `Ask`; garantir que `deny` da `ToolPolicy` não seja contornada por servidor `trusted=true` (hoje `McpTool::decision` **ignora `policy`** — verificar e documentar; se necessário, aplicar `policy.decide_path` sobre argumentos que contenham caminhos antes de `Allow`). |
| `crates/beca-agent/tests/mcp_stdio.rs` | Ampliar: (1) `trusted=false` ⇒ `Decision::Ask` e nenhuma chamada sem aprovação; (2) `trusted=true` ⇒ `Decision::Allow`; (3) `tools/list` → `mcp_<server>_<tool>` visível no `ToolRegistry` e `tools/call` retorna erro marcado `is_error`; (4) servidor que falha no handshake não derruba o registry. |
| `docs/agents.md`, `docs/wiki.md` | Documentar MCP-first, lista de tools nativas de sistema que permanecem, e política de `trusted`. |

**Critérios de aceite:** com servidor MCP de busca configurado, a voz **e** o chat conseguem usar `mcp_<server>_<tool>` (mesmo registry); `trusted=false` nunca executa sem confirmação; nenhuma nova tool Rust criada para Web Search/Drive; `cargo test -p beca-agent --test mcp_stdio` verde.

---

### Etapa 5 — Unificar config, documentação e validação final

**Dependência:** Etapas 3 e 4. **Risco: BAIXO.**

| Arquivo | Mudança precisa |
|---|---|
| `crates/beca-core/src/config.rs` | `[modules.voice]` reduzido a áudio/TTS/wake/UI: `enabled`, `daemon_url`, `mode`, `prefer_sample_rate`, `channels`, `script`, `respond`, `tts_command`, `ui`, `wake`. Campos LLM antigos continuam aceitos na desserialização (compatibilidade) mas ignorados; testes de parse com config antiga e nova. |
| `docs/schema/config.example.toml` | Remover do `[modules.voice]` as opções `respond_command`, `respond_stream`, `llm_url`, `llm_model`, `fallback_models`; substituir por nota "modelo, memória, tools e MCP vêm de `[modules.ai]`"; explicitar `tts_command`. |
| `docs/agents.md` | Atualizar bullets de `beca-voice`, `beca-ai` e `beca-agent` (fluxo único de entrada; voz só captura/STT/TTS/wake; `ai.ctl submit-voice`), gotcha do auto-spawn e de confirmação não interativa por voz. |
| `docs/wiki.md` | Atualizar § `[modules.voice]`, § `[modules.ai.mcp]`, tabela de comandos e fluxo voz→chat. |
| `docs/architecture.md` | Registrar o contrato único `ai.ctl submit-voice` e o único dono de `session.json` (seção 4 ou nova subseção); manter histórico de fases intacto. |
| `AGENTS.md` (se aplicável ao projeto Beca) | Nenhuma alteração necessária; o guia de agentes do Beca é `docs/agents.md` + `AGENTS.md` do repo. |

**Validação final obrigatória:**
```bash
cargo fmt --check
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

---

## 5. Plano de testes e smoke

### 5.1 Automatizados (sem Wayland/Hyprland/áudio)

- `cargo test -p beca-agent`: prompt com `VOICE_SPEECH_HINT`, `Message::user` de transcript, `ToolPolicy`, `McpTool`.
- `cargo test -p beca-agent --test mcp_stdio`: handshake, `mcp_<server>_<tool>`, `trusted=false` → `Ask`, erro `isError`, servidor falho.
- `cargo test -p beca-ai`: `AiSession` com `origin` opcional e compatibilidade com `session.json` legado, `api_messages` com `voice_hint` no system prompt.
- `cargo test -p beca-ui`: `take_chunk`, `sanitize_for_speech`, `speak` (com `tts_command` falso), parsing de eventos `ai_client`.
- `cargo test -p beca-core`: `VoiceModuleConfig` aceita campos antigos e novos; `McpServerConfig.trusted` default `false`.
- `cargo test --workspace` + `cargo clippy --workspace --all-targets` + `cargo fmt --check`.

### 5.2 Integração / live (`#[ignore]`, ambiente real)

- `crates/beca-ui/tests/streaming_live.rs` reescrito: requer `ai:serve`, `q-rs`/endpoint IA e daemon de voz; valida `submit_voice` → deltas → TTS.
- Teste de integração manual de `ai.ctl` (sem microfone): `printf 'submit-voice {"transcript":"oi"}\n' | socat - $XDG_RUNTIME_DIR/beca/ai.ctl` e conferir linhas `delta`/`done` e `session.json`.

### 5.3 Smoke checklist (Hyprland + áudio)

1. Com `ai:serve` **parado**: `beca mod voice:show` (ou `voice:converse` / wake), falar uma pergunta curta → `ai:serve` sobe automaticamente, transcript é enviado a `ai.ctl`, TTS fala a resposta.
2. Abrir `beca mod ai:show`: a pergunta de voz e a resposta aparecem no histórico como uma conversa única.
3. Digitar no chat uma pergunta que dependa do turno de voz ("o que eu perguntei agora há pouco?") → resposta usa o contexto.
4. Usar uma ferramenta por voz ("pesquise na web ..." com servidor MCP configurado) → `mcp_<server>_<tool>` aparece no histórico/painel Ferramentas; com `trusted=false`, a confirmação é tratada conforme D4/regra de não-auto-aprovação.
5. `beca mod ai:cancel` durante resposta de voz → TTS para, nenhuma bolha vazia em `session.json`.
6. `beca mod voice:wake on` + frase de wake → orb responde pelo mesmo residente e mesmo histórico.
7. `beca mod voice:transcribe -i <wav>` (pipe/stdout) continua funcionando sem tocar em IA (invariante §7 de `docs/architecture.md`).
8. Verificar `grep -rn "stream_and_speak\|generate_response\|SPEECH_SUFFIX\|llm_url" crates/beca-ui/src/voice crates/beca-voice` → restam apenas `tts_command` e referências de compatibilidade documentadas.

---

## 6. Dependências, riscos e sequência

```text
Etapa 0 (snapshot + baseline)
   └── Etapa 1 (contrato único em beca-agent)
         └── Etapa 2 (ai.ctl submit-voice + voz → residente)
               ├── Etapa 3 (remover LLM da voz + auto-spawn ai:serve)
               │     └── Etapa 5 (config/docs + validação final)
               └── Etapa 4 (MCP-first + auditoria trusted)
                     └── Etapa 5
```

| Risco | Etapa | Impacto | Mitigação |
|---|---|---|---|
| Perda de `crates/beca-agent/` não rastreado | 0 | Crítico | Snapshot commitado em worktree antes de qualquer mudança; baseline `cargo test --workspace` |
| Dois escritores de `session.json` / corrida de runs | 2 | Alto | `AiStorage` só em `beca-ai`; `run_id` descarta eventos tardios; guard `shared.streaming` |
| Confirmação/`question` sem UI na voz | 2 | Alto | Não auto-aprovar `Ask`; resposta curta de erro orientando ao chat (referendo explícito no futuro) |
| `ai.ctl` half-duplex / travamento de streaming | 2 | Alto | Manter conexão aberta com canal `mpsc` por `run_id`, timeout de connect/read e `cancel` |
| Voz falhar quando `ai:serve` não está up | 3 | Médio | `ensure_resident_ai()` no daemon + `ensure_ai_resident()` em `beca-voice` via `beca-process` (sem ciclo de dependência) |
| MCP `trusted=true` contornando `ToolPolicy` | 4 | Alto | Auditoria em `McpTool::decision`; default `trusted=false`; testes `mcp_stdio.rs` |
| Configs antigas de `[modules.voice]` quebrarem | 5 | Baixo | Campos deprecados mantidos no desserializador; testes de compatibilidade em `beca-core` |

**Definição de pronto:** voz e chat compartilham `AiSession`/`AiStorage`, `ToolRegistry` (incl. MCP), memória e skills; nenhuma chamada LLM ou `RespondConfig.llm_*` permanece em `beca-voice`/`beca-ui/src/voice`; `cargo fmt --check`, `cargo check --workspace`, `cargo test --workspace` e `cargo clippy --workspace --all-targets` com exit 0; smoke checklist §5.3 integralmente aprovado; docs e `config.example.toml` sincronizados.

# Plano técnico (revisado) — Unificação no motor de IA via `office-gateway` (chat + voz)

> **Estado:** proposta revisada (baseline do beca sem alterações de runtime por este documento).
> **Data:** 2026-12-25 · **Baseline:** `2194ef5`.
> **Fontes de verdade do contrato:** `~/office-agent/main/services/gateway/` e `~/office-agent/main/services/telegram-go/internal/gateway/` (clone idêntico em `~/office-agent-dev`).
> **Planos anteriores (já executados):** [`unificacao-motor-ia.md`](unificacao-motor-ia.md) e [`unificacao-motor-ia-execucao.md`](unificacao-motor-ia-execucao.md) (baseline `0356a66`, 2026-12-24; merges `c14f80e`, `2194ef5`). Eles unificaram voz+chat no motor local `beca-agent`/`beca-ai` via `ai.ctl` (`submit-voice`). Este plano **substitui o motor local** pelo `office-gateway`.
> **Escopo:** fazer o beca usar o `office-gateway` como **único** motor de IA (chat + voz unificados), reaproveitando a stack/binário existente do gateway; beca vira cliente fino.
> **Fora de escopo:** redesenho visual; troca de STT/TTS/captura/wake; implementação/alteração do `office-gateway` ou do `opencode serve`; empacotamento/deploy da stack do gateway; implementação dos servidores MCP de capacidades do beca (apenas mapeamento/contrato neste plano).

## 0. Revisão em relação à versão inicial

| Item | v1 | Revisão |
|---|---|---|
| Gate F0 | assumia `cargo fmt --check` limpo | **falso no baseline `2194ef5`**: falha em `crates/beca-ai/src/runner.rs:319`. Corrigido em F0. `cargo check --workspace` passa; `cargo test --workspace` confirmado em F0. |
| Contrato WS | "a confirmar no gateway" | **confirmado** na seção 3, com envelope, `id`, `ModelRef`, `agent`, `once`/`always`/`reject`, `fast_reply`, ausência de `cancel`/`resume`. |
| F3 / UI | "`crates/beca-ui` lê `session.json`" | **impreciso**: Slint não lê sessão; quem possui `AiStorage` e popula a UI é `crates/beca-ai/src/runner.rs`. |
| F6 / remoção | "desativar `beca-agent`" | acrescentar 5 testes em `crates/beca-agent/tests/` e `src/tools/subagent.rs` que dependem de `HttpBackend`/`ProviderConfig`. |
| F1 / deps | "crate exata a confirmar" | `tungstenite` (sync) encaixa no modelo thread-based de `beca-ai` sem introduzir runtime async; `Cargo.lock` não tem WS crate. |
| Documentação | 4 docs | incluir `.opencode/agents/beca/reviewer.md` (apontava para o plano antigo D1–D4) e corrigir "13 crates" → 16 em `docs/agents.md`. |

## 1. Contexto e objetivo

Hoje o beca mantém motor LLM próprio: `crates/beca-agent/src/provider.rs` (`HttpBackend`, SSE OpenAI-compatible, fallback de modelos), `crates/beca-core/src/config.rs` (`AiModuleConfig` com `url/model/api_key*/fallback_models` + `tools/memory/skills/mcp`), `crates/beca-ai/src/runner.rs` (loop `Agent::run_with_callbacks`, `ToolRegistry`, `AiSession`/`AiStorage` gravando `$XDG_STATE_HOME/beca/ai/session.json`), `crates/beca-ai/src/server.rs` (`ai.ctl submit-voice` → `delta/confirm/question/done` com `run_id`). Voz e chat já convergem em `ai.ctl`, mas ainda executam o LLM localmente.

Objetivo: **um único motor (gateway/opencode) para chat e voz**, com beca como cliente fino; preservar o contrato local `ai.ctl` e o estado de captura/STT/TTS/wake/UI no beca.

## 2. Decisões

1. **Gateway é o motor único.** Nenhuma chamada HTTP direta a provedor e nenhuma execução local de tools/MCP pelo beca após F2.
2. **`beca-ai` vira adaptador `ai.ctl` ↔ WS do gateway**, mantendo o contrato de socket e eventos de voz (compatibilidade total com `crates/beca-ui/src/voice/ai_client.rs` e `crates/beca-voice`).
3. **Uma sessão de gateway por contexto local/single-user**, identificada por `session_id` persistido em `$XDG_STATE_HOME/beca/ai/gateway_session.json` (apenas `session_id` + `title` — **não** é log de conversa). Voz e chat reutilizam esse `session_id`, garantindo a mesma sessão.
4. **Histórico da UI é espelho efêmero** derivado dos eventos do gateway (sem `session.json` como fonte de verdade). O gateway não expõe transcript por WS, então após reinício do beca a UI começa vazia mas mantém o mesmo `session_id` (o modelo preserva o contexto).
5. **Fallback de modelo = nova sessão** com o próximo `ModelRef` configurado, apenas em erro de criação/modelo; não há lista HTTP de fallback no beca.
6. **Fail-closed em permissões**: `permission.asked` nunca é auto-aprovado; voz responde `"reject"` e orienta ao chat; chat exibe Permitir/Negar.
7. **Referências de implementação**: `services/telegram-go/internal/gateway/client.go` (handshake, correlator, dispatcher, reconnect) e `services/voice/voice_daemon/gateway.py` + `confirm_gate.py` (tradução de eventos e gate de voz). O cliente Rust deve ser isolado em `crates/beca-ai/src/gateway/` com testes contra servidor WS fake.

## 3. Contrato real do gateway (verificado)

**Transporte:** `ws://127.0.0.1:4097/ws` (`GATEWAY_WS_PORT`, default 4097; `GATEWAY_AUTH_TOKEN` **obrigatório** — `config.Validate()` rejeita token vazio). HTTP de health/metrics: `GATEWAY_HTTP_PORT`, default `4099` no código (`README.md` e cliente Python citam `4098`; não depender da porta HTTP no beca). `CheckOrigin` permissivo → manter bind local.

**Envelope:** `{"type":"...","id":"...","payload":{...},"trace_id":"..."}`. Todo tipo **client→gateway** exige `id` não vazio (`proto.ValidateMessage` em `internal/chat/proto/message.go`); a resposta correlaciona pelo mesmo `id`. Eventos assíncronos do gateway não trazem `id`. Read limit 64 KiB; ping/pong a cada 30 s; `ClientIdleTimeout` 600 s.

| Direção | `type` | `payload` | Observações |
|---|---|---|---|
| C→G | `auth` | `{token}` | 1º frame; antes dele: `error{NOT_AUTHENTICATED}` |
| G→C | `auth.ok` / `auth.error` | `{client_id}` / `{reason}` | correlacionado por `id` |
| C→G | `session.create` | `{title, agent?, model?}` | `model` é `ModelRef{providerID,modelID}` (não string); `agent` **deve** ser informado aqui — o backend ignora `agent` em `message.send` |
| G→C | `session.created` / `session.error` | `{session_id}` / `{session_id?, error}` | modelo fica fixo nesta sessão |
| C→G | `message.send` | `{session_id, agent, model?, parts:[{type:"text",text}]}` | assíncrono; `agent` obrigatório na struct |
| G→C | `message.sent` | `{session_id}` | **só** confirma aceitação pelo backend; turno ainda está em curso |
| G→C | `message.fast_reply` | `{session_id, intent?, text}` | resposta determinística do orchestrator; **backend não é chamado** — tratar como turno completo |
| C→G | `session.destroy` | `{session_id}` | chama `DELETE /session/:id` no backend; encerra/desinscreve |
| C→G | `session.list` | `{client_id?}` | → `session.list.result{sessions,total}` (metadados, sem transcript) |
| G→C | `event` | `{sessionID, event, data}` | SSE do opencode repassado; `sessionID` em camelCase |
| G→C | `permission.asked` | `{session_id, request_id, tool, prompt?}` | também pode chegar como `type:"event", event:"permission.asked", data:{...}` — **tratar os dois** |
| C→G | `permission.respond` | `{session_id, request_id, response}` | `response` ∈ `"once"` \| `"always"` \| `"reject"` (enum `Permission.Reply`); `"yes"`/`"no"` são da API de tasks, **não** usar aqui |
| G→C | `permission.responded` | `{request_id, ok}` | ack do respond |
| G→C | `error` | `{code, message}` | ex.: `NOT_AUTHENTICATED`, `INVALID_MESSAGE`, `POST_FAILED`, `PERMISSION_FAILED` |
| C→G | `ping` | `{}` | → `pong{server_time}` |

**Eventos de turno** (`type:"event"`): `session.text.delta` (`data.delta`), `session.text.ended` (`data.text`), `session.tool.*`, `session.error`, `session.execution.succeeded` → `session.idle`, `session.execution.failed` → `session.error`. **Terminais**: `session.idle`, `session.error`, `session.deleted`, `session.execution.succeeded`, `session.execution.failed` — nenhum deve ser descartado como "evento novo" (ver `ADR-020-gateway-ws-read-dispatch-split.md` no repo do gateway: bloquear o reader durante round-trip de permissão causou deadlock no telegram-bot).

**Ausências do protocolo:** não há `session.resume`, `seq`/replay de eventos nem `cancel`/`abort`. Retomada = persistir `session_id` e enviá-lo em `message.send` (o gateway reinscreve a sessão via `AddSession` em `main.go:323-328`); reconciliação/poda pode descartar sessões mortas após restart do `opencode serve`.

**Exemplo de fluxo (1 turno):**
```json
{"type":"auth","id":"r1","payload":{"token":"..."}}
{"type":"session.create","id":"r2","payload":{"title":"Beca","agent":"office/office-assistant"}}
{"type":"message.send","id":"r3","payload":{"session_id":"ses_x","agent":"office/office-assistant","parts":[{"type":"text","text":"oi"}]}}
{"type":"event","payload":{"sessionID":"ses_x","event":"session.text.delta","data":{"delta":"Olá"}}}
{"type":"event","payload":{"sessionID":"ses_x","event":"session.execution.succeeded","data":{}}}
```

## 4. Arquitetura alvo

```text
[UI Chat (texto)] ─┐
                   ├─> ai.ctl (Unix socket; contrato preservado)
[Voz: captura/STT] ┘        |
                            v
                 beca-ai (adaptador fino, residente local)
                   - cliente WS: auth + correlator + event reader separados
                   - 1 session_id persistido; reanexa via message.send
                   - traduz submit-voice/texto -> message.send
                   - traduz eventos -> VoiceEvent / UI mirror (delta/confirm/done)
                   - permission.respond{once|reject}
                            |
                            | WS ws://127.0.0.1:4097/ws
                            v
                 office-gateway ──> opencode serve (LLM + tools/MCP)
```

## 5. Sessão, histórico, tools e capacidades

- **Persistência mínima no beca:** `$XDG_STATE_HOME/beca/ai/gateway_session.json` (`{"session_id":"...","title":"..."}`), gravado em `session.created` e limpo em `new-session`. Substitui `session.json` como estado de sessão; **`session.json` deixa de ser gravado**.
- **Início do residente:** carrega `session_id` salvo; reautentica e reenvia `message.send` com esse id (reanexa). Se `session.list` não o contém ou o gateway responde `session.error`/`POST_FAILED` indicando sessão desconhecida → `session.create` **uma vez** e novo aviso ao usuário.
- **UI de histórico:** `crates/beca-ai/src/runner.rs` mantém `UiTranscript` em memória, populado por `session.text.delta`/`ended`, `message.fast_reply`, `permission.asked` e eventos `session.tool.*`; `refresh_ui(&prompt, &history, ...)` continua alimentando os modelos Slint existentes (`crates/beca-ui/ui/ai/*` **sem mudança**). Sem reconstrução de transcript após restart (limitação do protocolo, aceita).
- **Memória/conversa, tools e MCP:** pertencem ao `opencode serve`/gateway. `ToolRegistry`, `McpConnection`, `AiMemoryConfig`, `AiSkillsConfig`, `system_prompt*` saem do caminho ativo.
- **Capacidades desktop (`beca_notify`, `beca_clipboard`, `beca_audio`, `beca_media`, `beca_mod`):** reexpostas como servidor MCP local registrado no `opencode serve` da stack do gateway (F5, incremental). Nomes expostos ao modelo e política de confirmação seguem o contrato do opencode/gateway, **não** o prefixo `mcp_<server>_<tool>` do harness antigo (a validar em F5). Até F5, essas ferramentas ficam indisponíveis via agente — aceite explícito.
- **Permanece no beca:** captura/STT/TTS/wake, UI/overlay/Slint, config local (`[modules.voice]`, geometrias da UI), `ai.ctl`, orquestração de residente.

## 6. Config e auth

`[modules.ai]` em `crates/beca-core/src/config.rs` (`AiModuleConfig` já é `#[serde(default)]`, garantindo compatibilidade):

| Campo novo | Default | Finalidade |
|---|---|---|
| `gateway_url` | `"ws://127.0.0.1:4097"` | endpoint WS; anexar `/ws` se não houver path |
| `gateway_token` | `""` | token explícito (evitar em configs versionadas) |
| `gateway_token_env` | `"GATEWAY_AUTH_TOKEN"` | variável de env |
| `gateway_token_file` | `""` | arquivo de uma linha, `~/` expandido |
| `agent` | `"office/office-assistant"` | passado na `session.create` **e** no `message.send` |
| `model_provider`, `model_id` | `""` | `ModelRef` opcional na `session.create` (vazio = default do backend) |
| `session_title` | `"Beca"` | título da sessão |
| `request_timeout_secs` | `15` | deadline de requests correlacionados (`message.send` segue o turno) |

**Precedência do token:** `gateway_token` > `gateway_token_env` > `gateway_token_file` (mesmo padrão de `resolved_api_key()`). Nunca logar nem serializar o token. Como o gateway exige `GATEWAY_AUTH_TOKEN` não vazio, falta de token produz erro acionável: *"gateway indisponível ou sem autenticação; configure gateway_token*/GATEWAY_AUTH_TOKEN e inicie a stack office-gateway"*.

**Deprecar (manter desserialização tolerante, ignorar no runtime):** `url`, `api_key*`, `fallback_models`, `system_prompt`, `max_messages`, `tools`, `memory`, `skills`, `mcp` — exceto geometrias da UI (`prompt_width/height`, `sidebar_width/height`, `margin`), que continuam em uso.

## 7. Permissões e confirmações

| Gateway | Origem chat/UI | Origem voz |
|---|---|---|
| `permission.asked{session_id,request_id,tool,prompt}` | `StreamEvent::ConfirmRequest` → UI Permitir/Negar (ou `sim`/`neg`) → `permission.respond{response:"once"\|"reject"}` | `VoiceEvent::Confirm` + `permission.respond{response:"reject"}` imediato + aviso curto "precisa de confirmação no chat"; **nunca** `"once"`/`"always"` |
| Timeout / queda WS / `permission.responded{ok:false}` | falhar seguro, erro visível, sem nova tentativa silenciosa | falhar seguro, aviso curto |

`question` e progresso de ferramentas não são tipos dedicados do protocolo gateway: mapear `session.tool.*` para `StreamEvent::ToolStarted/ToolFinished` quando os campos existirem, e tratar `question` como confirmação/aviso fail-closed. Validar com servidor WS fake em F4 antes de prometer paridade com os cards atuais.

## 8. Cancelamento e resiliência

- **Gap confirmado:** não existe `cancel` no proto do gateway. `ai.ctl cancel` (F2) **não** abortará o turno no backend: o adaptador interrompe a leitura local, emite `done{error:"cancelled"}`, descarta eventos tardios por `run_id` e bloqueia nova submissão até evento terminal ou reinício de sessão. `session.destroy` abortaria por remover a sessão no backend, mas destrói o contexto — **não** usar em `cancel`; reservar para `new-session`.
- **Reconexão:** backoff exponencial 1 s → 30 s com jitter (referência: `office_shared/gateway_client.py` / `telegram-go`), reautenticar e reanexar `session_id`; não há replay de eventos perdidos, então marcar turno em voo como erro em queda de conexão.
- **Concorrência:** uma submissão por vez no adaptador (guarda `streaming` + `run_id` já existente em `beca-ai/src/runner.rs`), com fila explícita ou rejeição clara para a segunda; chat e voz compartilham a mesma sessão.
- **Leitura nunca bloqueada:** event reader independente do correlator de requests; `permission.asked` não pode impedir o processamento de `permission.responded` ou eventos terminais (regressão ADR-020).

## 9. Mudanças por crate/arquivo

| Arquivo | Mudança |
|---|---|
| `crates/beca-core/src/config.rs` | adicionar campos `gateway_*`/`agent`/`model_provider`/`model_id`/`session_title`/`request_timeout_secs` + `resolved_gateway_token()`; marcar campos LLM locais como deprecados (compat) |
| `crates/beca-ai/src/gateway/` (**novo**) | cliente WS isolado: envelope, `id` correlacionado, auth, `session.create/list/destroy`, `message.send`, `permission.respond`, event reader, reconnect; módulo de tradução de eventos; testes com WS fake |
| `crates/beca-ai/Cargo.toml` | trocar `beca-agent`/`ureq` por `tungstenite` (+ `serde_json`); sem runtime async novo |
| `crates/beca-ai/src/server.rs` | **preservar** `ai.ctl`: `submit-voice` (8 KiB), `VoiceEvent` (`delta/confirm/question/done`, `run_id`), `cancel`, comandos legados |
| `crates/beca-ai/src/runner.rs` | substituir `Agent`/`backend_from_config`/`AiSession`/`AiStorage` pelo pump do cliente gateway + `UiTranscript` efêmero + `gateway_session.json`; manter `refresh_ui`, `streaming`/`run_id` e UI de confirmação |
| `crates/beca-ai/src/agent.rs`, `session.rs` | remover montagem de `HttpBackend`/limites e gravação de `session.json`; `agent.rs` vira fábrica de `GatewayConfig` ou é fundido no módulo gateway |
| `crates/beca-ui/src/voice/ai_client.rs`, `crates/beca-ui/ui/ai/*` | **sem mudança de contrato**; só ajustes se `VoiceEvent` ganhar campos opcionais |
| `crates/beca-voice/src/lib.rs`, `crates/beca-daemon/src/{control.rs,handlers/{ai,voice}.rs}` | manter `ensure_ai_resident()`/`ai:serve`; atualizar mensagens de erro para "gateway indisponível" |
| `crates/beca-agent/**` | fora do caminho ativo em F2; remoção física em F6 inclui `tests/*.rs` e `src/tools/subagent.rs` |
| `docs/schema/config.example.toml`, `docs/{agents,architecture,wiki}.md`, `.opencode/agents/beca/reviewer.md` | atualizar para gateway-como-motor, nova config, depreciações, contrato de permissões; corrigir "13 crates" → 16 e apontar reviewer para este plano |

## 10. Riscos em aberto

| Risco | Mitigação |
|---|---|
| `ai.ctl cancel` não aborta turno no gateway (sem tipo `cancel` no proto) | comportamento explícito documentado em F2; se aborto real for requisito, vira proposta de mudança no gateway (fora de escopo) |
| `question`/`session.tool.*` sem tipos dedicados no gateway | mapear o que `data` fornecer; manter fail-closed e validar com WS fake em F4 |
| Sem replay de eventos nem transcript por WS | `UiTranscript` efêmero + `session_id` persistido; aceitar histórico vazio após restart |
| `GATEWAY_HTTP_PORT` 4098 vs 4099 | não depender da porta HTTP no beca; WS 4097 é a interface |
| F5: nome/política de tools MCP no opencode | validar na stack do gateway antes de registrar servidor MCP do beca |
| Token do gateway | `*_env`/`*_file`, nunca em claro em docs/logs |

## 11. Plano de execução em fases

Gate ao fim de cada fase: `cargo fmt --check && cargo check --workspace && cargo test --workspace`.

- **F0 — Baseline e contrato (sem runtime):** corrigir `fmt` em `runner.rs:319`; confirmar `cargo test --workspace`; registrar o contrato da seção 3; fixar chave de contexto = `gateway_session.json` por instalação.
- **F1 — Cliente gateway + config:** módulo `beca-ai/src/gateway/` e campos `gateway_*` em `beca-core`; testes unitários contra WS fake (auth.ok/auth.error, `id` correlacionado, `ModelRef`, `fast_reply`, deltas/terminais, `permission.asked` nos dois formatos, `once`/`reject`, reconnect, timeout 15 s, reader não bloqueado).
- **F2 — Troca do motor:** `runner.rs` passa a usar o cliente; `submit-voice`/`cancel`/`run_id` preservados; `session.json` deixa de ser gravado; `gateway_session.json` passa a ser o único estado de sessão; erro claro quando gateway/auth falha.
- **F3 — UI alinhada:** `UiTranscript` derivado dos eventos alimenta `refresh_ui`; Slint inalterado; voz permanece em `ai_client.rs`.
- **F4 — Permissões ponta a ponta:** `permission.asked` → Permitir/Negar no chat (`once`/`reject`) e `reject`+aviso na voz; testes de não-auto-aprovação e de não-bloqueio do reader.
- **F5 — Capacidades beca como MCP (incremental):** servidor MCP stdio local e registro no `opencode serve`; validar chamada via gateway.
- **F6 — Limpeza e docs:** remover `HttpBackend`/`provider.rs`, `ToolRegistry`, `AiStorage` e `beca-agent` do workspace após limpar testes dependentes; sincronizar docs e reviewer; smoke manual voz+chat na mesma sessão, permissão, queda de gateway.

## 12. Critérios de aceite

- Voz e chat usam o mesmo `session_id` no gateway (verificável por `session.list` e continuidade de contexto), com `gateway_session.json` como único estado de sessão no beca.
- Nenhuma chamada HTTP a provedor LLM nem execução local de tools/MCP a partir do beca; `session.json` não é mais gravado.
- `ai.ctl submit-voice` preservado, com `delta`/`done` em streaming para TTS; `cancel` local fail-closed e documentado quanto à limitação do gateway.
- `permission.asked` → `"once"` apenas por confirmação explícita no chat; voz sempre `"reject"` + aviso; timeout/queda nunca aprova.
- `message.fast_reply` tratado como resposta completa; eventos terminais nunca descartados; sem segredos em código/docs/logs.
- `cargo fmt --check`, `cargo check --workspace`, `cargo test --workspace` e `cargo clippy --workspace --all-targets` com exit 0; docs/config example sincronizados.

## 13. Fora de escopo

- Alterar o protocolo/implementação do `office-gateway` ou do `opencode serve` (consumo apenas; divergências viram proposta separada).
- STT/TTS/wake/UX visual/captura de áudio.
- Multi-sessão avançada, roteamento multiusuário, ou sincronização offline.
- Reescrita da UI Slint além do necessário para desacoplar da sessão local.
- Migração de provedores/modelos no lado do gateway (responsabilidade da stack existente).

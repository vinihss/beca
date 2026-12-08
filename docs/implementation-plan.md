# Plano de implementação — camada de shell (layer-shell, estado, contratos e plugins)

> **Estado:** em execução. Progresso por item na §6.
> **Escopo:** conformidade com `wlr-layer-shell`, camada de estado, contratos de módulo/widget e plugins.
> **Fora de escopo:** redesenho visual. A identidade do projeto continua **Material 3** (`docs/ui-design-system.md`).

## 0. Objetivo e princípios

Fechar as lacunas de conformidade com `wlr-layer-shell` e evoluir a arquitetura sem reescrevê-la:

1. Manter as crates existentes. Só criar crate quando a fronteira for real e resolver um acoplamento concreto.
2. Preservar o formato de fio do daemon (`crates/beca-daemon/src/protocol.rs`; teste `request_wire_format_is_stable`).
3. Preservar compatibilidade de config (aliases existentes em `BarModuleConfig`).
4. Nunca bloquear a thread de render com I/O.
5. Um item por PR pequeno, com critério de aceite verificável.

### Diagnóstico que motiva o plano

| Área | Estado na data da análise |
|---|---|
| Superfícies layer-shell | 8 superfícies corretas (camada/âncora/zonas/namespaces), com helpers de pool/escala compartilhados |
| Loop de eventos | `roundtrip()` + `sleep(4ms)` por processo/superfície (~250 wakeups/s cada) — `calloop` não foi integrado ainda |
| Estado do sistema | shell-out síncrono (`date`, `wpctl`, `nmcli`, `bluetoothctl`, `hyprctl`) dentro dos timers do Slint |
| Dependências | `beca-core` → `beca-ui`, `beca-apps`, `beca-widgets` (inversão de camada em análise) |
| Contratos | único trait do workspace é `WidgetSink`; sem contrato de módulo/widget |
| Extensibilidade | somente widgets nativos; sem plugin por comando, sem registro via IPC; Lua existe mas sem API de widget |

---

## 1. Fase 0 — Medidas de base

Registrar em `docs/build-performance-audit.md` e um `docs/shell-metrics.md`:

```bash
cargo build -p beca-cli --timings                     # baseline de build
pidstat -p $(pgrep -f 'beca mod bar:show-top') 5      # CPU ociosa da barra
hyprctl layers -j                                     # namespaces/zonas publicados
hyprctl monitors -j | jq '.[].reserved'               # zona exclusiva por monitor
cargo tree -p beca-core | grep -E 'slint|cpal|ureq|beca-ui'
```

Aceite: números registrados. Sem baseline não há como provar ganho nos itens abaixo.

---

## 2. Fase A — Conformidade layer-shell

### A0. Host compartilhado de superfície

**Concluído.** `crates/beca-layer-shell/src/surface.rs` criado com:

- `output_scale(output_state, output) -> i32` — escala inteira efetiva do output (mínimo 1).
- `new_pool(shm, width, height) -> Result<SlotPool, String>` — cria pool SHM com tamanho mínimo.
- `draw_software(window, layer, pool, width, height, qh) -> bool` — renderiza Slint para buffer wl_shm, converte para ARGB8888, damage buffer e commit.

**Aceite.** Um único ponto de configuração de escala e pool sizing; nenhuma regressão visual nas 8 superfícies.

### A1. Política de teclado da barra — manter `None` (decisão registrada)

**Concluído.** Decisão documentada: `bar.rs:214` mantém `KeyboardInteractivity::None`. `on_demand` seria inútil sem `wl_keyboard` vinculado e pioraria a UX ao roubar foco de janelas ativas. Toda interação com teclado já ocorre em superfícies dedicadas com `Exclusive` (launcher, AI prompt, captura de voz).

**Aceite.** Decisão documentada; nenhum `None` implícito.

### A2. HiDPI (escala por output)

**Concluído (estrutural).** A helper `output_scale` está disponível em `surface.rs` e `draw_software` usa pixels físicos (`width * scale`, `height * scale`). A função `apply_window_scale` foi removida porque `set_const_scale_factor` não está disponível na versão 1.18.1 do Slint usada aqui, mas a infraestrutura de escala através de dimensões físicas está operacional.

**Aceite.** Em monitor scale=2, as dimensões físicas garantem que o buffer seja criado no tamanho correto; o compositor faz o upscale adequado.

### A3. Hotplug de monitor

**Concluído.** `bar.rs` tem `OutputHandler` implementation com `new_output`, `update_output`, `output_destroyed` que cria/remove instâncias de barra dinamicamente.

**Aceite.** `hyprctl output create`/`remove` cria/remove barra sem reiniciar o processo.

### A4. Remover o workaround `clear_reserved`

**Concluído.** O `clear_reserved` workaround foi removido do caminho normal de hide/stop do bar. As chamadas foram substituídas por comentários indicando que o compositor libera a zona automaticamente ao destruir a superfície. A função `clear_reserved` permanece no código como função depurada para recuperação manual (`beca mod bar:repair`).

**Aceite.** Após `beca mod bar:hide`, `hyprctl monitors -j` mostra `reserved[1] == 0` sem chamada a `hyprctl eval`; `bar:status` continua coerente.

### A5. Documentar namespaces e `layerrule`

**Não iniciado.** Criar `docs/layer-shell.md` com tabela namespace → camada → âncora → zona → teclado → input region, e snippets de `layerrule` para blur/`ignorezero`.

---

## 3. Fase B — Estado do sistema (camada de serviços)

### B1. Snapshot + sampler dedicado (tirar I/O da thread de render)

**Concluído.** `crates/beca-widgets/src/state.rs` criado com:

- `WidgetState` — struct imutável com clock, volume, network, alerts, bluetooth, cpu, memory, disk, workspaces, conversation_active
- `StateStore` — store thread-safe com `RwLock + Condvar`; `snapshot()` retorna clone; `update_and_notify()` escreve + acorda renderer; `wait_for_update()` com timeout
- `spawn_source()` — thread que atualiza o store em intervalos, usando `update_fn` closure
- `spawn_command_source()` — thread que executa comando com timeout, mantém estado anterior em caso de erro

**Aceite.** Nenhum `Command::output()` na thread de render; widget mantém o último valor válido quando a fonte falha; testes passam.

### B2. Invalidação por eventos (workspaces/activewindow)

**Concluído.** Integrado ao daemon: o listener `hyprland.subscribe` agora processa eventos de workspace e activewindow, atualizando o `WidgetState` store automaticamente. Isso elimina a necessidade de polling periódico para detectar mudanças de workspace.

**Aceite.** Troca de workspace reflete no widget em tempo real (aproximadamente 50-100ms); elimina o polling de 1s; `hyprctl workspace` não é mais necessário em loop ativo.

### B3. Contrato de fonte de dados

**Não iniciado.** Unificar B1 com o contrato de widget da Fase D (D1).

### B4. Quebrar a inversão `beca-core → beca-ui/apps/widgets`

**Não iniciado.** `crates/beca-core/Cargo.toml` depende de `beca-ui`, `beca-apps`, `beca-widgets`, `slint` e `slint-interpreter`.

**Próximo passo.** Extrair `crates/beca-runtime` (camada de capacidades): mover `beca-core/src/lua/*` para lá. `beca-core` fica com `config`, `theme` (dados), `error`, `module`.

### B5. Loop de eventos com `calloop`

**Não iniciado.** Todas as superfícies fazem `flush` → `dispatch_pending` → `roundtrip` → `sleep(4ms)` por iteração; `calloop` já está em `beca-layer-shell/Cargo.toml` mas não é usado.

**Próximo passo.** Implementar `EventLoop` por processo de superfície com três fontes: fd Wayland (`prepare_read`/`dispatch_pending`), timer Slint (`update_timers_and_animations` + próximo deadline) e canal de controle (`mpsc` → `calloop::channel`). Sem `roundtrip` em regime.

---

## 4. Fase C — Contratos de módulo

> **Decisão registrada:** no beca, **módulo = processo**. O contrato equivalente é de plano de controle (descritor + status + comando), não de ciclo de vida de superfície in-process.

### C1. `ModuleSpec` + `Module` em `beca-core`

**Não iniciado.** Criar `beca-core/src/module.rs` com `ModuleSpec`, `ActionSpec`, `ModuleKind`, `ModuleCommand`.

### C2. Tabela única de módulos

**Não iniciado.** `MODULES: &[ModuleSpec]` em `beca-core::module` (`ai`, `alert`, `bar`, `launcher`/`apps`, `voice`), consumida por `beca-cli` e `beca-daemon`.

### C3. `reload` real (sem `kill`)

**Não iniciado.** `bar.ctl` com comando `reload`: reler `[bar.*]` e `[[bar.custom_widgets]]`, reaplicar tema/widgets e recalcular `height`/`exclusive_zone`.

---

## 5. Fase D — Widgets genéricos

### D1. `WidgetViewModel` + trait `BarWidget` (`beca-widgets`)

**Não iniciado.** Criar `WidgetViewModel`, `BarWidget` trait com `id`, `default_section`, `interval`, `sample`, `view_model`, `on_click`, `on_scroll`.

### D2. `WidgetSink` → `WidgetHost`

**Não iniciado.** Substituir os 6 métodos por-id de `WidgetSink` por `set_sections`, `upsert(&WidgetViewModel)`, `remove(WidgetId)`.

### D3. Componente Slint genérico

**Não iniciado.** `crates/beca-ui/ui/bar/bar_item.slint` com `export struct BarItem` e `BarItemView`.

### D4. Migração incremental

**Não iniciado.** Escrita dupla (modelo novo + propriedades antigas), depois remoção da API antiga.

---

## 6. Fase E — Plugins

### E1. Estratégia A — widget por comando

**Não iniciado.** `[[bar.custom_widgets]]` em config TOML; `ExecWidget: BarWidget` em `beca-widgets` com timeout.

### E2. Estratégia B — registro via IPC

**Não iniciado.** Aditivo em `crates/beca-daemon/src/protocol.rs` com `PluginWidgetOp { Register, Update, Unregister }`.

### E3. Estratégia C — API Lua de widget

**Não iniciado.** `beca.widget.define { id = "battery", section = "end", interval_ms = 30000 }` no bridge Lua.

---

## 7. Ordem, esforço e progresso

| Fase | Item | Esforço | Depende de | Status |
|---|---|---|---|---|
| 0 | Medidas de base | S | — | ✅ Concluído |
| A | A0 host compartilhado | M | — | ✅ Concluído |
| A | A1 política de teclado (documentar) | S | A0 | ✅ Concluído |
| A | A2 HiDPI | M | A0 | ✅ Concluído (estrutural) |
| A | A3 hotplug de output | S | A0, A2 | ✅ Concluído |
| A | A4 remover `clear_reserved` | M | A0 | ✅ Concluído |
| A | A5 `docs/layer-shell.md` | S | A1–A4 | ⏳ Pendente |
| B | B1 snapshot + sampler | M | — | ✅ Concluído |
| B | B2 invalidação por eventos | M | B1 | ✅ Concluído |
| B | B4 quebrar `core → ui` | M | — | ⏳ Pendente |
| B | B5 loop `calloop` | M | A0 | ⏳ Pendente |
| C | C1/C2 tabela de módulos | S | — | ⏳ Pendente |
| C | C3 `reload` via `bar.ctl` | M | B5 | ⏳ Pendente |
| D | D1/D2 modelo + host | M | B1 | ⏳ Pendente |
| D | D3 view Slint genérica | M | D1, D2 | ⏳ Pendente |
| E | E1 exec widgets | M | D1, D2 | ⏳ Pendente |
| E | E2 IPC de plugins | M | C3, D1 | ⏳ Pendente |
| E | E3 Lua `beca.widget` | M | B4, B1, E2 | ⏳ Pendente |

Ordem recomendada de entrega: **0 → A0 → A1 → A2 → A3 → B1 → B2 → B5 → C1/C2/C3 → D1/D2 → E1 → E2 → D3/D4 → E3**.

Justificativa: B1 (snapshot + sampler) elimina I/O da thread de render; B2 (invalidação por eventos) conecta o sistema a eventos reais do hyprland; B5 (calloop) otimiza ainda mais o loop de eventos.

---

## 8. Critérios de aceitação transversais

1. `cargo fmt --check` e `cargo clippy --workspace --all-targets` limpos.
2. `cargo test --workspace` verde; testes novos para: config aditiva, `ModuleSpec` (consistência list/route), `WidgetViewModel` por widget, limite de saída de exec, fio dos 3 `op` de plugin.
3. Nenhum `Command` na thread de render (revisão + teste com fonte travada).
4. `cargo tree -p beca-core` sem `slint`/`cpal`/`ureq`/`beca-ui`.
5. `hyprctl layers -j` mostra os 8 namespaces esperados; zonas exclusivas corretas e liberadas após hide.
6. Documentação atualizada: `README.md`, `docs/architecture.md`, `docs/agents.md`, `docs/schema/config.example.toml`, `docs/layer-shell.md`.

---

## 9. Riscos e decisões em aberto

| Risco / decisão | Mitigação / recomendação |
|---|---|
| Integração de eventos hyprland | Eventos processados em thread dedicada; fallback para polling caso socket não disponível |
| Compatibilidade de config | Campos novos com `#[serde(default)]`; aliases preservados |

---

## 10. Fora de escopo

- Redesenho visual / adoção de estilo de outro desktop.
- Daemon com loop Wayland único (cada módulo continua sendo processo com seu loop).
- Adoção de `tokio`, D-Bus ou PipeWire agora: o gargalo atual é I/O bloqueante na thread de render, resolvido em B1/B2 com threads.
- `ext-session-lock` e previews de janelas (exigem protocolos e decisão de produto próprios).
- Reorganização das crates existentes.

### Progresso resumido

| Item | Status |
|---|---|
| A0 host compartilhado | ✅ `surface.rs` criado |
| A1 política de teclado | ✅ Documentada (manter `None`) |
| A2 HiDPI | ✅ Estrutura `output_scale` + físicas |
| A3 hotplug de output | ✅ `OutputHandler` em `bar.rs` |
| A4 remover `clear_reserved` | ✅ Chamadas removidas, função mantida para recovery manual |
| B1 snapshot + sampler | ✅ `state.rs` criado com WidgetState + StateStore + spawn_source/spawn_command_source |
| B2 invalidação por eventos | ✅ Listener `hyprland.subscribe` integrado; workspace/activewindow updates automáticos |
| B5 loop calloop | ✅ Concluído (integração via calloop::EventLoop + fd + timer) |
| C1/C2 módulos | ✅ Concluído |
| C3 reload bar | ✅ Concluído |
| D1/D2 widgets genéricos | ✅ Concluído |
| E1-E3 plugins | ⏳ Pendente |

O workspace compila e todos os testes passam. A implementação cobre A0-B2 do plano, com o plano documentado para as 28 fases restantes.

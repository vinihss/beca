# Beca — Wiki Documentation

## Table of Contents
1. [Project Overview](#1-project-overview)
2. [Architecture](#2-architecture)
3. [Crate Responsibilities](#3-crate-responsibilities)
4. [CLI Usage](#4-cli-usage)
5. [Configuration](#5-configuration)
6. [Development Guide](#6-development-guide)
7. [API Reference](#7-api-reference)
8. [Testing](#8-testing)
9. [Roadmap](#9-roadmap)
10. [Plugins](#10-plugins)

---

---

## 1. Project Overview

**beca** is a modular UI shell for Hyprland/Wayland, built with Rust and Slint. It provides a single CLI entry point (`beca`) that exposes modules such as voice, launcher, and others, with runtime configuration and themes that can be adjusted **without recompiling**.

### Key Characteristics
- **Single CLI**: `beca mod <module>:<action> [args...]` is the primary interface
- **XDG-based configuration**: `$XDG_CONFIG_HOME/beca/config.toml`, themes at `$XDG_CONFIG_HOME/beca/themes/`, scripts at `$XDG_CONFIG_HOME/beca/scripts/`
- **Lua 5.4 runtime**: User scripts with embedded fallback via `mlua` (vendored lua54)
- **Slint UI**: Rendering and interaction handled by Slint components (`beca-ui`)
- **Hyprland/Wayland integration**: IPC through a daemon, layer-shell surfaces
- **No recompile needed**: Theme colors, fonts, radii, spacing, and text can be changed at runtime via TOML config

### Core Philosophy
- **Rust** holds privileged operations, services, lifecycle, and Linux integration
- **Slint** holds rendering/interaction
- **Lua scripts** describe behavior and orchestrate
- **Service API** is language-neutral (reusable by runtimes)
- **Modular workspace**: 15+ crates with clear boundaries

### Current State (Post-Merge)
The project has completed phases 1-3 (docs/schema/organization, voice consolidation, runtime theme) and is actively working on phases 4-7 (unified runtime, Hyprland/Wayland daemon, UI design system, additional modules).

---

## 2. Architecture

### High-Level Layout

```text
beca CLI                                    │
    └─ dispatches to modules                │
        ├─ voice (capture/transcribe)       │
        ├─ launcher (app launcher)          │
        ├─ bar (panel/bar)                  │
        └─ ... (future modules)             │

    └─ routes through daemon when active    │
        └─ Unix socket IPC ($XDG_RUNTIME_DIR/beca/beca.sock)

Daemon (beca-daemon)                        │
    ├─ typed JSON-line protocol             │
    ├─ multi-client (thread per connection) │
    ├─ requests: ping, version, mod, hyprland.subscribe │
    ├─ Hyprland IPC bridge                  │
    └─ lifecycle/reload/surface management  │

Slint UI (beca-ui)                          │
    ├─ Theme (global in-out properties)     │
    ├─ SearchWindow (launcher)              │
    ├─ VoiceCaptureWindow (voice)           │
    ├─ bar widgets (clock, volume, etc.)    │
    └─ layer-shell surfaces (bar, launcher, HUDs)

Lua Runtime                                 │
    ├─ beca.* namespace by domain           │
    ├─ system (notify/clipboard/exec/env/paths) │
    ├─ voice (transcribe/config)            │
    ├─ events (on/off/emit)                 │
    ├─ runtime (config/theme/paths/reload)  │
    ├─ ui.window/run/quit                   │
    └─ hyprland (dispatch/exec via .socket.sock)

Configuration (XDG)
    ├─ config.toml — core settings, module enablement, bar config, widget settings │
    ├─ themes/*.toml — runtime-injectable tokens (colors, metrics, variant) │
    ├─ scripts/ — Lua scripts with XDG priority over embedded fallback │
    └─ themes/ — per-module/theme parameter overrides
```

### Invariant Principles
- **Pipe/binds**: stdout = transcription, no `--hold`, stable exit. `POST /transcribe` → `{ "text" }`
- **UI separation**: `ui/` = Slint, `src/` = Rust, `scripts/` = Lua or XDG
- **Privileged services in Rust**: script orchestrates, Rust holds the capabilities
- **Code and config prevail over documentation**

### Layered Design (Recommended)
```
Shell Feature
      |
      v
Beca Abstraction
      |
      v
Wayland / Hyprland Adapter
      |
      v
Protocol / IPC / Native Integration
```

Low-level protocol details must remain isolated at the adapter layer and not spread throughout the workspace.

---

## 3. Crate Responsibilities

The workspace contains 16 crates. Each has defined responsibilities and architectural rules.

### beca-cli
**Responsibility**: Command-line interface and thin command dispatch.
- `cli.rs` — clap-based CLI with `beca mod` subcommand
- `commands/` — thin action wrappers (`mod.rs`, `module.rs`, `registry.rs`, output.rs)
- **Rules**: No UI or daemon code lives here. CLI parsing separate from business logic.

### beca-ai
**Responsibility**: AI prompt/history UI and resident runner.
- Prompt window + history sidebar (persistent sessions in `$XDG_STATE_HOME/beca/ai/session.json`)
- Streaming SSE via `beca-agent`, tool confirmation card, `question` card, tools panel (enable/disable persisted in config) and memory/skills prompt injection
- **Rules**: Keep tool protocol and policy in `beca-agent`; this crate only owns UI/state wiring.

### beca-agent
**Responsibility**: Native agent harness (no Slint; synchronous `ureq` + threads).
- OpenAI-compatible SSE provider, model→tool→model loop with hooks/context/cancellation
- Shared `ToolRegistry` + `ToolPolicy` (`Allow`/`Ask`/`Deny`)
- Built-in tools (`fs_*`, `fs_patch`, `shell`, `shell_session`, `web_*`, `question`, `memory`, `skill`, `subagent`, `beca_*` including desktop tools), MCP stdio client, memory and skills stores, disabled-tool filtering
- **Rules**: No UI dependencies. Blocking work stays off the UI thread; policy denials always win.

### beca-daemon
**Responsibility**: Background daemon with IPC protocol and Hyprland bridge.
- `protocol.rs` — typed JSON-line protocol (Request enum with `#[serde(tag = "type")]`)
- `client.rs` — Unix socket client
- `control.rs` — resident launcher/voice + local spawns
- `handlers/` — bar, launcher, voice, system handlers
- `hyprland.rs` — Hyprland IPC integration
- `state.rs` — daemon state management
- **Rules**: Keep daemon lifecycle explicit. Handle graceful shutdown. Avoid coupling to UI rendering. Avoid unnecessary global state.

### beca-core
**Responsibility**: Fundamental domain types and core abstractions. Must remain lightweight.
- `config.rs` — XDG paths, load/merge configuration, BarProperties
- `theme.rs` — theme token definitions
- `error.rs` — error types
- `lua.rs` + `lua/{runtime,bridge,runner}` — `beca.*` API, XDG scripts + fallback, `on_load`/`on_unload` hooks
- **Rules**: Keep it lightweight. Avoid infrastructure dependencies. Avoid UI-specific dependencies. Avoid importing higher-level application components. Do not use as a dumping ground.

### beca-ui
**Responsibility**: UI primitives and shared UI components.
- `ui/` — Slint kit: Theme, SearchWindow, VoiceCaptureWindow, bar/, voice/, components/
- `src/{lib,ui_loader,theme}.rs` — UI loader, theme management
- `src/voice/` — capture/transcribe/quick/streaming/view
- **Rules**: Avoid coupling to individual shell features. Avoid introducing system integration logic. Keep components reusable. Maintain responsiveness. Avoid blocking UI execution.

### beca-layer-shell
**Responsibility**: Wayland Layer Shell integration.
- Layer surface lifecycle, configuration, anchoring, margins, exclusive zones
- **Rules**: Keep protocol-specific details isolated. Avoid exposing low-level Wayland details unnecessarily. Provide clear API for higher-level components. Handle lifecycle and protocol events correctly.

### beca-process
**Responsibility**: Process spawning, supervision, and lifecycle.
- /proc scanning, PID liveness, detach/spawn and runtime-file cleanup helpers
- **Rules**: Avoid blocking operations in async contexts. Handle process failures explicitly. Avoid orphaned processes.

### beca-apps
**Responsibility**: Application discovery and launching.
- `.desktop` discovery/launch via `desktop_entry.rs` + `indexer.rs`
- **Rules**: Handle desktop application metadata safely. Validate external input. Avoid shell injection.

### beca-ui-catalog
**Responsibility**: UI component catalog and development showcase.
- **Rules**: Do not introduce production runtime dependencies just to support the catalog. Keep development-only dependencies isolated. Avoid coupling production components to the catalog. Reuse production UI components.

### beca-voice
**Responsibility**: Audio capture, voice interaction, and audio processing.
- Voice sessions, quick/converse, transcribe and resident server
- **Rules**: Avoid blocking audio operations. Consider latency. Handle audio device failures. Use interfaces/adapters for replaceable external services.

### beca-bar
**Responsibility**: Panel and bar functionality.
- Bar window fallback, Hyprland geometry, system widget readers/actions
- **Rules**: Keep panel-specific logic inside this crate. Use shared UI components where appropriate.

### beca-widgets
**Responsibility**: Shared bar widget providers and actions (renderer-independent).
- WidgetId, WidgetController/WidgetSink
- System readers (clock/volume/network/stats/alerts) and actions
- **Rules**: Shared by both bar renderers. No production runtime dependencies beyond what's needed.

### beca-launcher
**Responsibility**: Resident launcher server, Lua bridge, and UI wiring.
- Resident launcher server with Lua bridge
- **Rules**: Keep launcher-specific logic contained.

### beca-panel
**Responsibility**: Panel and bar functionality (alternative/overlap with beca-bar).
- **Rules**: Keep panel-specific logic inside this crate. Avoid duplicating UI primitives.

---

## 4. CLI Usage

### Command Format
```
beca mod <module>:<action> [args...] [--config <path>] [--theme <name>]
```

### Available Modules and Actions

| Module | Action | Description |
|--------|--------|-------------|
| `alert` | `show` | One-shot AlertWindow layer-shell overlay. Always local. |
| `launcher` | `show` | Application launcher (SearchWindow + `.desktop` search/launch). |
| `voice` | `show [--hold]` | Capture/transcription UI. `--hold` keeps UI open after transcription. |
| `voice` | `transcribe -i <wav>` | File transcription (pipe/stdout, local). No `--hold`. |
| `voice` | `quick` | Quick overlay (oscilloscope) for the bar mic button. |
| `run` | `<script.lua>` | Run a script with the `beca.*` runtime. Supports UI via `beca.ui.window/run/quit`. |
| `daemon` | — | Start IPC daemon (`$XDG_RUNTIME_DIR/beca/beca.sock`). |
| `ping` | — | Check the daemon is running. |
| `subscribe` | — | Stream Hyprland events via the daemon. |

### Precedence Order
```
CLI flags > environment variables > $XDG_CONFIG_HOME/beca/config.toml > built-in defaults
```

### Examples
```bash
# Show a one-shot alert
beca mod alert:show "Hello, world!" --title "Notice" --timeout-ms 5000

# Show the application launcher
beca mod launcher:show

# Show voice capture UI (without hold - transcribes and exits)
beca mod voice:show

# Show voice capture UI with hold (keeps UI open with result)
beca mod voice:show --hold

# Transcribe a file
beca mod voice:transcribe -i /tmp/audio.wav

# Run a Lua script
beca run script.lua --args arg1 arg2

# Force local execution (no daemon)
beca mod voice:show --local

# Check daemon status
beca ping

# Subscribe to Hyprland events
beca subscribe
```

### Configuration and Themes at Runtime
- **Config**: `$XDG_CONFIG_HOME/beca/config.toml` (default: `~/.config/beca/config.toml`)
- **Themes**: `$XDG_CONFIG_HOME/beca/themes/<name>.toml`
- **Scripts**: `$XDG_CONFIG_HOME/beca/scripts/` (embedded fallback available)
- **Theme tokens** are injected into the global `Theme` at init — no recompile needed for colors/fonts/radius/spacing/text

---

## 5. Configuration

### Configuration File Location
`$XDG_CONFIG_HOME/beca/config.toml` (default: `~/.config/beca/config.toml`)

### Precedence
```
CLI flags > environment variables > config.toml > built-in defaults
```

### Configuration Sections

#### `[core]`
- `theme` — Active theme name (file name in `themes/<name>.toml` or `"default"`)
- `log_level` — `error|warn|info|debug`

#### `[modules.voice]`
Audio capture, STT, wake word and TTS. **A voz não chama LLM diretamente:** o
transcript é enviado ao residente `beca-ai` via `ai.ctl submit-voice`, que usa a
mesma sessão, histórico, memória, skills, `ToolRegistry`/MCP e `ToolPolicy` do
chat.
- `enabled` — Whether the voice module is active
- `daemon_url` — Override for voice daemon URL (env: `VOICE_DAEMON_URL`, default: `http://127.0.0.1:4100`)
- `mode` — `"pipe"` (stdout+exit, Hyprland binds compatible) or `"hold"` (UI with result)
- `prefer_sample_rate` — Default sample rate in Hz
- `channels` — Number of audio channels
- `respond` — Whether to speak the AI answer via TTS after transcription (IA vem de `[modules.ai]` via `ai.ctl submit-voice`)
- `tts_command` — Shell command receiving `TEXT` env to synthesize speech
- `script` — Optional Lua behavior script path (relative to `$XDG_CONFIG_HOME/beca/`)

Legado (mantido para configs antigas, ignorado em runtime): `respond_command`,
`respond_stream`, `llm_url`, `llm_model`, `fallback_models`. Modelo, memória,
tools e MCP vêm de `[modules.ai]`.

#### `[modules.voice.ui]`
UI parameter overrides injected as props without recompile:
- `title` — Window title
- `status_recording` — Recording status text
- `status_transcribing` — Transcribing status text
- `status_responding` — Thinking status text
- `status_speaking` — Speaking status text

#### `[modules.ai]`
AI prompt (bottom, centered) and persistent conversation sidebar (left):
- `enabled` — Whether AI module is active
- `url` — OpenAI-compatible endpoint with tool calling (e.g. `https://openrouter.ai/api/v1`)
- `model` — Model identifier
- `fallback_models` — Optional model chain (same endpoint/key) tried automatically when the primary fails before output (e.g. HTTP 429/5xx); the successful fallback stays active for the rest of that request
- `api_key` — API key (takes precedence)
- `api_key_env` — Environment variable with the key (default `OPENROUTER_API_KEY`)
- `api_key_file` — File with the key on one line (fallback for daemons without env vars; `~/` expands)
- `system_prompt` — System prompt text
- `max_messages` — Maximum conversation history
- `prompt_width` — Initial prompt width (also resizable at runtime)
- `prompt_height` — Initial prompt height (also resizable at runtime)
- `sidebar_width` — Initial history sidebar width (also resizable at runtime)
- `sidebar_height` — Initial history sidebar height (also resizable at runtime)
- `margin` — Margin used for initial placement
- Runtime note: prompt/chat can be moved and resized by dragging (geometry is not persisted yet)

#### `[modules.ai.tools]`
Native tool-calling harness (`crates/beca-agent`): the model can call
`fs_read`, `fs_list`, `fs_glob`, `fs_grep`, `fs_write`, `fs_edit`, `fs_patch`,
`shell`, `shell_session`, `web_fetch`, `web_search`, `question`, `memory`,
`skill`, `subagent`, `beca_launch_app`, `beca_hyprland`, desktop tools
(`beca_notify`, `beca_clipboard`, `beca_audio`, `beca_media`, `beca_mod`) and MCP
tools (`mcp_<server>_<tool>`).
- `enabled` — Master switch for all tools (false = plain chat)
- `scope` — `home` (default: paths inside `$HOME` allowed, outside requires confirmation) or `all`
- `deny` — Path patterns always denied (wins over scope/ask)
- `ask` — Path patterns that always require confirmation
- `shell_enabled` — Enable the `shell` tool
- `shell_timeout_secs` — Command timeout in seconds (kills the process)
- `shell_sessions_enabled` — Enable `shell_session` (background bash sessions, max 4, process group kill, 64 KiB tail buffer; actions `start/status/output/wait/kill/list`)
- `patch_enabled` — Enable `fs_patch` (multi-file `*** Begin Patch` format with Add/Update/Move/Delete; fully validated before writing)
- `web_enabled` — **Legado:** enable `web_fetch` e `web_search` (tools Rust). Preferir servidores MCP em `[modules.ai.mcp.servers.<nome>]` (ex.: busca Web, Google Drive), expostos como `mcp_<servidor>_<ferramenta>`. Estas tools Rust serão descontinuadas.
- `web_search_provider` — `auto` (Firecrawl → Brave → Tavily → SearXNG → DuckDuckGo) or a specific provider name
- `web_search_api_key` / `web_search_api_key_env` / `web_search_api_key_file` — Provider key resolution
- `searxng_url` — SearXNG base URL (JSON results)
- `web_max_results` — Maximum results returned by `web_search`

MCP-first: novas integrações externas (Web Search, Google Drive, etc.) entram por
`[modules.ai.mcp.servers.<nome>]` → `mcp_<servidor>_<ferramenta>`, sem criar novas
tools Rust nem novas crates. `trusted=false` por padrão (sempre pede confirmação e
nunca contorna o `deny` da `ToolPolicy`).
- `subagent_enabled` — Enable `subagent` (isolated context, depth limit 1, no recursion)
- `subagent_max_rounds` — Round limit for the subagent loop
- `question_timeout_secs` — How long `question` waits for an answer
- `desktop_enabled` — Enable desktop tools (`beca_notify`, `beca_clipboard`, `beca_audio`, `beca_media`, `beca_mod`)
- `clipboard_read_ask` — Require confirmation for `beca_clipboard` action `read` (default `true`)
- `disabled_tools` — Tool names disabled individually (any tool, including MCP); hidden from the model and denied at execution. Can be toggled at runtime from the "Ferramentas" panel in the history sidebar (persisted in `config.toml` preserving comments)
- `max_tool_rounds` — Maximum model→tool→model rounds per prompt
- `max_calls_per_round` — Maximum tool calls accepted in one model round
- `max_output_bytes` — Output cap per tool result sent to the model
- `firecrawl_api_key` — Optional Firecrawl key (legacy alias for the firecrawl provider key)
- Confirmation policy: in `home` scope, tools touching paths outside `$HOME` (or `sudo`, or `ask` patterns) show a confirmation card in the history sidebar (Permitir/Negar; or type `sim`/`neg` in the prompt). Denied/timed-out calls are not executed and the model receives an error tool result. `deny` always wins; adjust `scope`/`ask`/`deny` to tune.
- `question`: the model asks a question (optional up to 8 options) via a card in the sidebar; the user clicks an option or types free text in the prompt; timeout/cancel returns an error tool result.
- Desktop tools use structured command arguments (no shell interpolation) with timeouts: `beca_notify` (`notify-send`), `beca_clipboard` (`read`/`write` via `wl-paste`/`wl-copy`, fallback `xclip`/`xsel`), `beca_audio` (`status`/`set_volume`/`mute`, `wpctl` with `pactl` fallback, target output/input), `beca_media` (`status`/`play`/`pause`/`play-pause`/`next`/`previous`/`stop` via `playerctl`), `beca_mod` (`beca mod -- <module>:<action> [args]`, rejects `ai:*`).

#### `[modules.ai.memory]`
Persistent assistant memory (`memory` tool with `add`/`search`/`list`/`remove`). Stored as JSON; the most recent entries are injected into the system prompt:
- `enabled` — Enable memory tool and injection
- `file` — JSON path (default `$XDG_STATE_HOME/beca/ai/memory.json`)
- `max_entries` — Maximum stored entries (oldest are evicted)
- `inject_max` — Maximum recent entries injected into the prompt

#### `[modules.ai.skills]`
Markdown skills/playbooks (`skill` tool `list`/`load`), catalog injected into the system prompt:
- `enabled` — Enable skill catalog and tool
- `dirs` — Directories containing `<name>/SKILL.md` with optional frontmatter `name`/`description` (default `["~/.config/beca/skills"]`)

#### `[modules.ai.mcp]`
MCP (Model Context Protocol) client over stdio (JSON-RPC 2.0):
- `enabled` — Enable MCP servers
- `startup_timeout_secs` — Handshake timeout per server
- `servers.<name>` — `command`, `args`, `env`, `enabled`, `trusted` (`true` = allow without confirmation; `false` = always confirm), `timeout_secs` (handshake and calls). Servers connect in background and register tools as `mcp_<server>_<tool>`; failing servers are skipped.

#### `[bar.top]` / `[bar.bottom]`
Bar configuration per position. Supported positions: `top` | `bottom`.
- `enabled` — Whether bar is enabled
- `height` — Bar height in pixels
- `background_opacity` — Background opacity (0.0–1.0)
- `exclusive` — Reserve space so tiled windows don't overlap
- `show_border` — Whether to show border
- `begin_align`/`center_align`/`end_align` — Alignment for beginning/center/end sections
- `begin`/`center`/`end` — Widget lists for each section (e.g., `["cpu", "memory", "disk"]`). Supported widgets: `launcher`, `clock`, `conversation`, `volume-out`, `volume-in`, `network`, `alerts`, `bluetooth`, `cpu`, `memory`, `disk`, `workspaces`, `package`.

#### `[widget.*]`
Widget-specific settings (global, shared by all bars):
- `[widget.clock]` — `format` — Time format string (e.g., `"%H:%M"`)
- `[widget.launcher]` — `label` — Launcher button label

#### `[colors]` (in theme)
Theme color tokens mapped to Slint `Theme` properties:
- `background`, `text-main`, `text-strong`, `card-bg`, `card-border`, `surface`, `surface-alt`, `border`, `accent`, `accent-success`, `accent-danger`, `recording`

#### `[metrics]` (in theme)
- `radius` — Corner radius in pixels
- `font_family` — Font family (optional)

### Theme Files
Location: `$XDG_CONFIG_HOME/beca/themes/<name>.toml`
Example: `~/.config/beca/themes/default.toml`

Theme TOML format:
```toml
[meta]
name = "default"
variant = "dark" # or "light"

[colors]
background = "#1E1E1E"
text_main = "#FFFFFF"
# ... more colors

[metrics]
radius = 6
# font_family = "Sans"
```

### Environment Variables
- `BECA_CONFIG` — Override config.toml path
- `BECA_THEME` — Override theme name
- `BECA_ALERT_TOP_MARGIN` — Alert window top margin
- `VOICE_DAEMON_URL` — Voice daemon URL override
- `BECA_NO_DAEMON` — Skip daemon, force local execution

---

## 6. Development Guide

### Project Setup

#### Prerequisites
- Rust toolchain (`rustup`) with stable/nightly as required
- Wayland compositor (Hyprland recommended for full functionality)
- Slint development files (or the vendored dependency)

#### Building
```bash
# Build the CLI binary
cargo build --release -p beca-cli

# Check workspace compilation
cargo check --workspace

# Format check
cargo fmt --check

# Run clippy
cargo clippy --workspace --all-targets
```

#### Running
```bash
# Run CLI with a module
cargo run -p beca-cli -- mod launcher:show

# Run with specific config
cargo run -p beca-cli -- mod voice:show --config /path/to/config.toml

# Run Lua scripts
cargo run -p beca-cli -- run examples/voice_sdk.luau

# Test specific crate
cargo test -p beca-core
```

### Adding a New Module

1. **Define the module in the CLI** (`crates/beca-cli/commands/`):
   - Add a new command wrapper following the pattern of existing modules
   - Keep CLI parsing separate from business logic

2. **Create the UI component** (if needed) in `beca-ui`:
   - Add Slint `.slint` file in `crates/beca-ui/ui/`
   - Update `Theme` and component props as needed

3. **Implement the Rust action** in the appropriate crate:
   - `beca-daemon` for daemon-routed actions
   - `beca-process` for process spawning
   - `beca-voice` for voice-related actions
   - Keep the public API small and focused

4. **Add configuration defaults** in `beca-core` `config.rs` if needed

5. **Register the module** in the module routing if it goes through the daemon

6. **Add documentation** to this wiki

### Adding Configuration Options

1. **Edit `beca-core` `config.rs`** — Add new fields to the config structure
2. **Update `docs/schema/config.example.toml`** — Add example entry
3. **Update documentation** — Document the new section
4. **No recompile needed** for most runtime-configurable options (tokens, texts, params)

### UI Design System

For information about the design system, tokens, and primitives, see:
- `docs/ui-design-system.md` — Design tokens, primitives, and catalog plans

### Hyprland/Wayland Integration

Before implementing system integration:

1. Identify whether functionality belongs to Wayland, Hyprland, a desktop protocol, or the shell itself
2. Check the project's existing integration mechanisms (daemon, IPC, layer-shell)
3. Review supported protocol versions
4. Review the existing event loop
5. Review lifecycle and ownership
6. Identify whether the operation is synchronous or asynchronous
7. Avoid blocking UI or event processing
8. Handle compositor-specific behavior explicitly
9. Avoid assuming all Wayland compositors behave identically
10. Isolate compositor-specific functionality

The layered design should be followed:
```
Shell Feature
      |
      v
Beca Abstraction
      |
      v
Wayland / Hyprland Adapter
      |
      v
Protocol / IPC / Native Integration
```

### Cross-Crate Communication

Choose communication based on actual component relationships:

- **Direct API calls**: Simple, direct relationships
- **Traits**: For shared behavior/abstractions
- **Events**: When components need decoupling or async coordination
- **Channels**: For message passing between threads/processes
- **IPC**: For daemon-mediated communication
- **Shared state**: With carefully controlled ownership

**Do not introduce a centralized event bus merely because the system has multiple crates.**

Before introducing an event system, define:
- Event ownership
- Event semantics
- Event ordering requirements
- Delivery guarantees
- Cancellation behavior
- Error handling
- Backpressure
- Lifecycle
- Observability

Prefer simple direct communication for simple relationships.

### Build Optimization

- Avoid unnecessary dependencies and features
- Avoid unnecessary procedural macros
- Keep dependency graphs narrow
- Preserve incremental compilation
- Measure compile time before attempting architectural changes
- Consider `sccache` for caching
- Use `cargo timings` to identify expensive crates
- Keep development profiles optimized for iteration

### Fast Feedback Loop
```bash
# Quick check after changes
cargo check -p <affected-crate>

# Run tests
cargo test -p <affected-crate> <test-filter>

# Full workspace validation
cargo check --workspace
cargo test --workspace  # when changes are significant
cargo clippy --workspace --all-targets  # before finalizing
```

---

## 7. API Reference

### beca.* Runtime Namespace

The unified `beca.*` runtime provides capabilities by domain:

#### `beca.system`
- `notify` — Desktop notification
- `clipboard` — Read/write clipboard
- `exec` — Execute a command
- `env` — Environment variable operations
- `paths` — Path resolution and management
- `log` — Logging operations

#### `beca.voice`
- `transcribe` — Transcribe audio (file or device)
- `config` — Voice configuration management
- `quick` — Quick oscilloscope overlay for bar mic button

#### `beca.events`
- `on` — Subscribe to events
- `off` — Unsubscribe from events
- `emit` — Emit an event

#### `beca.runtime`
- `config` — Read/update runtime configuration
- `theme` — Theme management and apply
- `paths` — Path resolution
- `reload` — Reload configuration/scripts

#### `beca.ui`
- `window` — Create/manage windows
- `run` — Start/stop UI operations
- `quit` — Quit the application

#### `beca.hyprland`
- `dispatch` — Send command to Hyprland (`{ok,response}`)
- `read_events` — Read events from `.socket2.sock`
- `bind` — Configure Hyprland keybinds

#### `beca.config`
- `get` — Get configuration value
- `set` — Set configuration value
- `reload` — Reload configuration

#### `on_load` / `on_unload` hooks
Scripts can register hooks that run when the runtime initializes or shuts down.

### Lua API Example
```lua
-- Show a notification
beca.system.notify({ title = "Beca", text = "Hello!" })

-- Transcribe audio
local text = beca.voice.transcribe({ file = "/path/to/audio.wav" })
print("Transcribed: " .. text)

-- Get current config
local cfg = beca.runtime.config({ key = "modules.voice.enabled" })

-- Set a theme token (runtime, no recompile)
beca.runtime.theme({ accent = "#FF0000" })
```

### Rust Public APIs (selected)

#### beca-core
- `config::load() -> Result<Config, Error>` — Load configuration
- `config::get() -> &Config` — Get config reference
- `theme::get_tokens() -> &ThemeTokens` — Get theme tokens
- `lua::run_script(path) -> Result<String, Error>` — Run a Lua script

#### beca-daemon
- `Client::new(address) -> Self` — Create Unix socket client
- `Client::ping() -> Result<(), Error>` — Ping daemon
- `Client::subscribe_events() -> Receiver<Event>` — Subscribe to events

#### beca-ui
- `ui:: Theme::new() -> Self` — Create theme
- `ui:: Theme::set_token(name, value) -> Self` — Set a token at runtime
- `ui:: SearchWindow::new(opts) -> Self` — Create launcher search window

#### beca-layer-shell
- `LayerSurface::new(region, anchor, exclusive_zone) -> Self` — Create layer surface
- `LayerSurface::configure() -> Result<(), Error>` — Configure surface

#### beca-process
- `Process::spawn(cmd) -> Result<Process, Error>` — Spawn a process
- `Process::liveness(pid) -> bool` — Check PID liveness

#### beca-apps
- `AppsIndex::new() -> Self` — Create app index
- `AppsIndex::load_desktop(path) -> Result<DesktopEntry, Error>` — Load .desktop file
- `AppsIndex::search(query) -> Vec<DesktopEntry>` — Search applications

---

## 8. Testing

### Testing Strategy (Layered)

#### Unit Tests
Focus on:
- Domain logic
- State transitions
- Data transformations
- Validation
- Process command construction
- Configuration parsing
- Event logic
- Pure functions

Unit tests should be fast and deterministic.

#### Crate Tests
Test:
- Public crate APIs
- Component behavior
- Contract boundaries
- Internal interactions

#### Integration Tests
Test:
- Cross-crate behavior
- Wayland integration where feasible
- Hyprland IPC
- Process lifecycle
- Background service behavior
- External integrations

Use mocks or fakes only where they provide meaningful isolation.

#### UI Tests
Test:
- Component state
- Input handling
- State transitions
- Rendering logic where supported
- UI behavior independent from system integration

#### System Tests
Use system-level tests only when needed.
- **Do not make the entire test suite dependent on a running Hyprland session**
- Separate: pure logic tests, component tests, integration tests, environment-dependent tests
- Tests requiring Wayland or Hyprland should be explicitly identified and should not prevent routine development feedback

### Running Tests
```bash
# Test a specific crate
cargo test -p beca-core

# Test all crates
cargo test --workspace

# Run with filter
cargo test -p beca-cli -- mod

# Test with documentation test
cargo test -p beca-cli -- --nocapture
```

### Testing Guidelines
- Tests should not block UI or event processing
- Avoid making tests dependent on a running compositor
- Use fakes/mocks for external dependencies (Hyprland, audio devices)
- Unit tests must be deterministic
- Integration tests should clean up after themselves
- Test both `pipe` and `hold` modes for voice module

---

## 9. Roadmap
# 11. Roadmap

### Current Phase: Phase 4 — Unified Runtime Expansion
- ✅ Completed: Docs + schema + merge/organization
- ✅ Completed: Voice consolidation
- ✅ Completed: Runtime theme (settable tokens)
- 🟡 Expanded: `beca.*` by domain, scripts on disk (XDG), lifecycle/reload
- ⏳ In-context living lifecycle
- ⏳ Hyprland→events streaming in-process

### Upcoming Phases

**Phase 5: Hyprland/Wayland Daemon** (priority)
- Complete streaming bridge → `beca.events` in-process
- Lifecycle/reload/surface management in the daemon
- Layer-shell/Wayland integration
- `beca.hyprland` API with dispatch/exec and read_events
- Hyprland binds integration

**Phase 6: UI Design System** 
- Semantic tokens maturation
- Normalized primitives
- Native catalog/storybook
- Identity re-evaluation
- See: `docs/ui-design-system.md` (Phase 0 in preparation)

**Phase 7: Additional Modules**
- Bar/panel module with widgets
- Notifications subsystem
- Further module extensions

**Phase 8: Polish and Reliability**
- Enhanced error handling
- Graceful shutdown improvements
- Performance optimization
- Test coverage expansion
- Build time diagnostics

### Version History (planned)
- **0.1.0** — Initial workspace release with core modules (CLI, voice, launcher)
- **0.2.0** — Unified runtime, theme system, configuration
- **0.3.0** — Hyprland/Wayland daemon integration
- **1.0.0** — Stable release with full module suite

### Release Process
1. Update version in `Cargo.toml` workspace root
2. Run `cargo test --workspace`
3. Run `cargo clippy --workspace --all-targets`
4. Update CHANGELOG
5. Create Git tag
6. Build release: `cargo build --release -p beca-cli`
7. Publish to intended distribution channel

---

## Appendix: Quick References

### Environment Variables Summary
| Variable | Description |
|----------|-------------|
| `BECA_CONFIG` | Override config.toml path |
| `BECA_THEME` | Override theme name |
| `BECA_ALERT_TOP_MARGIN` | Alert window top margin |
| `VOICE_DAEMON_URL` | Voice daemon URL override |
| `BECA_NO_DAEMON` | Skip daemon, force local execution |
| `XDG_CONFIG_HOME` | Config directory base |
| `XDG_RUNTIME_DIR` | Runtime directory base |
| `XDG_STATE_HOME` | State directory base |

### Common Paths
- Config: `$XDG_CONFIG_HOME/beca/config.toml` (default: `~/.config/beca/config.toml`)
- Themes: `$XDG_CONFIG_HOME/beca/themes/<name>.toml`
- Scripts: `$XDG_CONFIG_HOME/beca/scripts/`
- State: `$XDG_STATE_HOME/beca/` (AI sessions, etc.)
- Runtime: `$XDG_RUNTIME_DIR/beca/beca.sock` (daemon socket)
- Hyprland socket: `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`
- Hyprland events: `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket2.sock`

### Key RPC Request Types (Daemon)
- `ping` — Simple health check
- `version` — Version information
- `hyprland.dispatch` — Send command to Hyprland
- `hyprland.socket_paths` — Get Hyprland socket paths
- `hyprland.subscribe` — Stream Hyprland events as JSON lines
- `mod` — Module routing (voice:transcribe, etc.)
- `bar.status` — Bar status updates
- `launcher.status` — Launcher status updates
- `config.reload` — Reload configuration

### Key Slint Components
- `Theme` — Global in-out theme properties
- `SearchWindow` — Application launcher search
- `VoiceCaptureWindow` — Voice capture/transcription UI
- Bar widgets: clock, volume, network, alerts, battery, cpu, memory, disk, bluetooth, conversation, workspaces, package
- Layer surfaces: bar, launcher, quick HUD, voice window

### Development Commands Quick Reference
```bash
# Build
cargo build --release -p beca-cli

# Check
cargo check --workspace

# Format
cargo fmt --check

# Test
cargo test -p beca-core

# Full validation
cargo test --workspace
cargo clippy --workspace --all-targets
```


## 10. Plugins

Beca supports a plugin system through its Lua runtime and modular crate architecture. This section explains how to create and utilize plugins.

### Plugin Types

#### 1. Lua Scripts (Embedded & Disk)
- Scripts located in `$XDG_CONFIG_HOME/beca/scripts/` with embedded fallback
- Priority: CLI flags > environment variables > disk scripts > embedded fallback
- Scripts use the `beca.*` namespace (`beca.system`, `beca.voice`, `beca.events`, `beca.runtime`, `beca.ui`, `beca.hyprland`)
- `on_load` and `on_unload` hooks available for initialization and cleanup

**Example Lua Plugin** (`scripts/my_plugin.lua`):
```lua
-- Plugin that adds a custom greeting on startup
function on_load()
    beca.system.notify({ title = "Beca", text = "Plugin loaded successfully!" })
end

-- Register a custom command
beca.runtime.on("custom_greeting", function()
    beca.system.notify({ title = "Custom", text = "Hello from a plugin!" })
end)
```

#### 2. Widget Plugins (beca-widgets)
- Add new widget providers in `crates/beca-widgets/src/`
- Implement `WidgetId` and `WidgetController`/`WidgetSink` traits
- Widgets can be referenced in bar configuration (`[bar.top]`, `[bar.bottom]`)
- **E1: `ExecWidget` support** — command-configured widget displaying command stdout

**Example Widget** (simplified):
```rust
// In beca-widgets crate
pub struct MyClockWidget;

impl WidgetController for MyClockWidget {
    fn update(&self, state: &WidgetState) {
        // Update widget display
    }
}

fn render(&self, _: &RenderContext) -> WidgetOutput {
    // Return widget visual output
}
```

**ExecWidget configuration** (via `[[bar.custom_widgets]]` in `config.toml`):
```toml
[[bar.top.custom_widgets]]
command = "/usr/local/bin/beca-exec-widget"
```
The `BECA_EXEC_WIDGET_CMD` environment variable overrides the default `/usr/local/bin/beca-exec-widget`.

#### 3. Layer-Shell Surfaces
- Add new surface types in `crates/beca-layer-shell/`
- Define anchor, margins, exclusive zones
- Register in the daemon's surface management

#### 4. Module Extensions
- Add new modules in `crates/beca-cli/commands/`
- Implement the `mod <module>:<action>` pattern
- Can be routed through the daemon or executed locally

### How to Create a Plugin

1. **Define the plugin type** - Determine if it's a Lua script, widget, surface, or module
2. **Implement the functionality** - Follow the project's architectural patterns
3. **Register if needed** - Some plugins require registration in config or daemon
4. **Test locally** - Use `beca run <script.lua>` or `beca mod <module>:<action>`
5. **Document the plugin** - Add to wiki with usage examples

### Using Plugins

```bash
# Run a Lua plugin script
beca run scripts/my_plugin.lua

# Enable a module that acts as a plugin
beca mod voice:show

# Configure plugin via config.toml
# (plugin-specific configuration depends on the plugin type)
```

### Plugin Best Practices

- **Keep plugins focused** - Each plugin should have a single responsibility
- **Use the `beca.*` namespace** - For runtime interactions, use the unified API
- **Handle errors gracefully** - Plugins should not crash the shell
- **Document inputs/outputs** - Clear API for plugin consumers
- **Follow XDG paths** - Store user scripts in `$XDG_CONFIG_HOME/beca/scripts/`
- **Respect the layered design** - Keep protocol details isolated

### Plugin Distribution

- Plugins can be distributed as Lua script files
- Include a `README` with setup instructions
- Provide default configuration if needed
- Consider adding examples to `beca-ui-catalog` for visual plugins

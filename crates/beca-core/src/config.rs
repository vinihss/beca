use beca_widgets::WidgetId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::theme::{Theme, load_theme};

pub const DEFAULT_CONFIG_TOML: &str = include_str!("../../../docs/schema/config.example.toml");
pub const DEFAULT_THEME_TOML: &str =
    include_str!("../../../docs/schema/theme.default.example.toml");

#[derive(Debug, Clone)]
pub struct BecaPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub themes_dir: PathBuf,
    pub scripts_dir: PathBuf,
}

impl BecaPaths {
    pub fn resolve() -> Self {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));
        let config_dir = base.join("beca");
        Self {
            config_file: config_dir.join("config.toml"),
            themes_dir: config_dir.join("themes"),
            scripts_dir: config_dir.join("scripts"),
            config_dir,
        }
    }

    pub fn theme_file(&self, name: &str) -> PathBuf {
        let name = if name.ends_with(".toml") {
            name.to_string()
        } else {
            format!("{name}.toml")
        };
        self.themes_dir.join(name)
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.config_dir)?;
        fs::create_dir_all(&self.themes_dir)?;
        fs::create_dir_all(&self.scripts_dir)?;
        Ok(())
    }
}

fn seed_file(path: &Path, content: &str, force: bool) -> Result<bool, String> {
    if path.exists() && !force {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(true)
}

pub fn ensure_defaults(force: bool) -> Result<Vec<PathBuf>, String> {
    ensure_defaults_with_paths(&BecaPaths::resolve(), force)
}

pub fn ensure_defaults_with_paths(paths: &BecaPaths, force: bool) -> Result<Vec<PathBuf>, String> {
    paths
        .ensure_dirs()
        .map_err(|e| format!("create {}: {e}", paths.config_dir.display()))?;

    let mut created = Vec::new();
    let seeds = [
        (&paths.config_file, DEFAULT_CONFIG_TOML),
        (&paths.theme_file("default"), DEFAULT_THEME_TOML),
    ];
    for (path, content) in seeds {
        if seed_file(path, content, force)? {
            created.push(path.clone());
        }
    }
    Ok(created)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct Config {
    pub core: CoreConfig,
    pub shell: ShellConfig,
    pub modules: ModulesConfig,
    pub bar: BarsConfig,
    pub widget: WidgetsConfig,
    pub notifications: NotificationsConfig,
    pub osd: OsdConfig,
}

impl Config {
    pub fn bar_config_for(&self, position: &str) -> BarModuleConfig {
        self.bar.config_for(position)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreConfig {
    pub theme: String,
    pub log_level: String,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            theme: "default".into(),
            log_level: "info".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct ModulesConfig {
    pub voice: VoiceModuleConfig,
    pub ai: AiModuleConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BarsConfig {
    pub top: Option<BarModuleConfig>,
    pub bottom: Option<BarModuleConfig>,
}

impl BarsConfig {
    /// Returns the effective configuration for `top` or `bottom`.
    ///
    /// Missing sections keep their historical widget defaults. A section that
    /// exists but omits all three lists is also filled with those defaults;
    /// once at least one list is present, omitted lists mean "empty".
    pub fn config_for(&self, position: &str) -> BarModuleConfig {
        let mut cfg = if position == "bottom" {
            self.bottom.clone()
        } else {
            self.top.clone()
        }
        .unwrap_or_default();

        if cfg.begin.is_none() && cfg.center.is_none() && cfg.end.is_none() {
            let (begin, center, end) = Self::default_layout(position);
            cfg.begin = Some(begin);
            cfg.center = Some(center);
            cfg.end = Some(end);
        }
        cfg
    }

    fn default_layout(position: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        if position == "bottom" {
            (
                vec!["launcher".into()],
                Vec::new(),
                vec!["volume-out".into(), "volume-in".into(), "network".into()],
            )
        } else {
            (
                vec!["cpu".into(), "memory".into(), "disk".into()],
                vec!["clock".into(), "conversation".into(), "alerts".into()],
                vec!["bluetooth".into()],
            )
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BarModuleConfig {
    pub enabled: bool,
    pub height: f32,

    pub exclusive: bool,

    #[serde(alias = "opacity", alias = "bar_opacity", alias = "background-opacity")]
    pub background_opacity: f32,

    #[serde(alias = "border", alias = "show-border")]
    pub show_border: bool,

    #[serde(
        alias = "background-color",
        alias = "background_color",
        alias = "bar-background"
    )]
    pub background: Option<String>,

    pub begin_align: String,
    pub center_align: String,
    pub end_align: String,

    pub begin: Option<Vec<String>>,
    pub center: Option<Vec<String>>,
    pub end: Option<Vec<String>>,
}

impl Default for BarModuleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            height: 34.0,
            exclusive: true,
            background_opacity: 1.0,
            show_border: false,
            background: None,
            begin_align: "start".into(),
            center_align: "center".into(),
            end_align: "end".into(),
            begin: None,
            center: None,
            end: None,
        }
    }
}

impl BarModuleConfig {
    pub fn resolved_layout(&self) -> (Vec<String>, Vec<String>, Vec<String>) {
        let norm = |items: &Option<Vec<String>>| -> Vec<String> {
            items
                .as_ref()
                .map(|v| v.iter().filter_map(|s| Self::normalize_widget(s)).collect())
                .unwrap_or_default()
        };
        (norm(&self.begin), norm(&self.center), norm(&self.end))
    }

    fn normalize_widget(name: &str) -> Option<String> {
        WidgetId::parse(name).map(|id| id.as_str().to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct WidgetsConfig {
    pub clock: ClockWidgetConfig,
    pub launcher: LauncherWidgetConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    pub enabled: bool,
    pub anchor: String,
    pub margin_top: i32,
    pub margin_right: i32,
    pub margin_bottom: i32,
    pub margin_left: i32,
    pub width: u32,
    pub max_visible: usize,
    pub default_timeout_ms: u32,
    pub critical_timeout_ms: u32,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            anchor: "top-right".into(),
            margin_top: 12,
            margin_right: 12,
            margin_bottom: 12,
            margin_left: 12,
            width: 360,
            max_visible: 5,
            default_timeout_ms: 5000,
            critical_timeout_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OsdConfig {
    pub enabled: bool,
    pub anchor: String,
    pub margin_bottom: i32,
    pub default_duration_ms: u32,
}

impl Default for OsdConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            anchor: "bottom".into(),
            margin_bottom: 80,
            default_duration_ms: 1500,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockWidgetConfig {
    pub format: String,
}

impl Default for ClockWidgetConfig {
    fn default() -> Self {
        Self {
            format: "%H:%M".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherWidgetConfig {
    pub label: String,
}

impl Default for LauncherWidgetConfig {
    fn default() -> Self {
        Self {
            label: "Apps".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum VoiceMode {
    #[default]
    Pipe,
    Hold,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceModuleConfig {
    pub enabled: bool,
    pub daemon_url: String,
    pub mode: VoiceMode,
    pub prefer_sample_rate: u32,
    pub channels: u16,
    pub script: Option<String>,

    pub respond: bool,

    /// Legado: modelos/tools/MCP agora vêm de `[modules.ai]` via `ai.ctl submit-voice`.
    #[deprecated(note = "use [modules.ai] + ai.ctl submit-voice; mantido só para configs antigas")]
    pub respond_command: String,

    pub tts_command: String,

    /// Legado: streaming de IA agora é feito pelo residente `beca-ai`.
    #[deprecated(note = "voz sempre usa streaming via ai.ctl submit-voice")]
    pub respond_stream: bool,

    /// Legado: URL do LLM agora vem de `[modules.ai].url`.
    #[deprecated(note = "use [modules.ai].url")]
    pub llm_url: String,

    /// Legado: modelo agora vem de `[modules.ai].model`.
    #[deprecated(note = "use [modules.ai].model")]
    pub llm_model: String,

    /// Legado: fallbacks agora vêm de `[modules.ai].fallback_models`.
    #[deprecated(note = "use [modules.ai].fallback_models")]
    pub fallback_models: Vec<String>,
    pub ui: VoiceUiConfig,
    pub wake: VoiceWakeConfig,
}

#[allow(deprecated)]
impl Default for VoiceModuleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            daemon_url: "http://127.0.0.1:4100".into(),
            mode: VoiceMode::Pipe,
            prefer_sample_rate: 16000,
            channels: 1,
            script: None,
            respond: true,
            respond_command: String::new(),
            tts_command: String::new(),
            respond_stream: false,
            llm_url: "http://127.0.0.1:8787".into(),
            llm_model: "openrouter/openrouter/free".into(),
            fallback_models: vec!["groq/openai/gpt-oss-20b".into()],
            ui: VoiceUiConfig::default(),
            wake: VoiceWakeConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceWakeConfig {
    pub enabled: bool,
    pub phrase: String,
    pub aliases: Vec<String>,
    pub followup_timeout_ms: u64,
}

impl Default for VoiceWakeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            phrase: "olá mefisto".into(),
            aliases: vec![
                "ola mefisto".into(),
                "olá me fisto".into(),
                "ola me fisto".into(),
            ],
            followup_timeout_ms: 8000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiModuleConfig {
    pub enabled: bool,
    /// Legado: o motor de IA passa a ser o `office-gateway` (ignorado no runtime).
    pub url: String,
    pub model: String,
    /// Legado: fallback de modelo agora é criar nova sessão no gateway.
    pub fallback_models: Vec<String>,
    pub system_prompt: String,
    pub max_messages: usize,
    /// Chave de API do provedor (vazio usa `api_key_env`).
    pub api_key: String,
    /// Variável de ambiente de onde ler a chave quando `api_key` está vazia.
    pub api_key_env: String,
    /// Arquivo com a chave (uma linha; `~` expande para `$HOME`) usando como
    /// fallback quando `api_key` e a variável de ambiente não estão definidas.
    pub api_key_file: String,
    pub tools: AiToolsConfig,
    pub memory: AiMemoryConfig,
    pub skills: AiSkillsConfig,
    pub mcp: AiMcpConfig,
    /// Endpoint WebSocket do `office-gateway` (`/ws` anexado se ausente).
    pub gateway_url: String,
    /// Token do gateway (vazio usa `gateway_token_env` / `gateway_token_file`).
    pub gateway_token: String,
    /// Variável de ambiente com o token do gateway.
    pub gateway_token_env: String,
    /// Arquivo com o token do gateway (uma linha; `~/` expandido).
    pub gateway_token_file: String,
    /// Agente resolvido na criação da sessão e no `message.send`.
    pub agent: String,
    /// Provedor do `ModelRef` fixado na criação da sessão (vazio = default do backend).
    pub model_provider: String,
    /// Modelo do `ModelRef` fixado na criação da sessão (vazio = default do backend).
    pub model_id: String,
    /// Título usado em `session.create`.
    pub session_title: String,
    /// Prazo dos requests correlacionados ao gateway (segundos).
    pub request_timeout_secs: u64,
    pub prompt_width: u32,
    pub prompt_height: u32,
    pub sidebar_width: u32,
    pub sidebar_height: u32,
    pub margin: u32,
}

/// Política e limites das ferramentas que o agente AI pode executar.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiToolsConfig {
    pub enabled: bool,
    /// `home` (só `$HOME` liberado por padrão; fora pede confirmação) ou `all`.
    pub scope: String,
    /// Padrões de caminho sempre negados (vencem tudo).
    pub deny: Vec<String>,
    /// Padrões de caminho que sempre pedem confirmação.
    pub ask: Vec<String>,
    pub shell_enabled: bool,
    pub shell_timeout_secs: u64,
    /// Habilita `shell_session` (comandos em background com ciclo de vida próprio).
    pub shell_sessions_enabled: bool,
    /// Habilita `fs_patch` (patch multi-arquivo).
    pub patch_enabled: bool,
    pub web_enabled: bool,
    /// Provedor de busca: `auto`, `firecrawl`, `brave`, `tavily`, `searxng` ou `duckduckgo`.
    pub web_search_provider: String,
    /// Chave explícita do provedor de busca (opcional).
    pub web_search_api_key: String,
    /// Variável de ambiente com a chave do provedor de busca.
    pub web_search_api_key_env: String,
    /// Arquivo com a chave do provedor de busca (uma linha; `~/` expandido).
    pub web_search_api_key_file: String,
    /// URL base de uma instância SearXNG (formato JSON).
    pub searxng_url: String,
    /// Quantidade máxima de resultados de busca.
    pub web_max_results: usize,
    /// Habilita as ferramentas desktop (`beca_notify`, `beca_clipboard`,
    /// `beca_audio`, `beca_media`, `beca_mod`).
    pub desktop_enabled: bool,
    /// Exige confirmação para ler o clipboard (`beca_clipboard` action=read).
    pub clipboard_read_ask: bool,
    /// Nomes de ferramentas desativadas individualmente (qualquer tool,
    /// inclusive MCP). Pode ser alterado pela UI de ferramentas.
    pub disabled_tools: Vec<String>,
    /// Habilita `subagent` (subtarefa com contexto isolado).
    pub subagent_enabled: bool,
    /// Rodadas máximas do subagente.
    pub subagent_max_rounds: usize,
    pub max_tool_rounds: usize,
    pub max_calls_per_round: usize,
    /// Limite de bytes das saídas de ferramenta enviadas ao modelo.
    pub max_output_bytes: usize,
    /// Chave opcional do Firecrawl para `web.search` (legado; equivale a provedor firecrawl).
    pub firecrawl_api_key: String,
    /// Timeout da ferramenta `question` em segundos.
    pub question_timeout_secs: u64,
}

impl Default for AiToolsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            scope: "home".into(),
            deny: Vec::new(),
            ask: Vec::new(),
            shell_enabled: true,
            shell_timeout_secs: 30,
            shell_sessions_enabled: true,
            patch_enabled: true,
            web_enabled: true,
            web_search_provider: "auto".into(),
            web_search_api_key: String::new(),
            web_search_api_key_env: String::new(),
            web_search_api_key_file: String::new(),
            searxng_url: String::new(),
            web_max_results: 5,
            desktop_enabled: true,
            clipboard_read_ask: true,
            disabled_tools: Vec::new(),
            subagent_enabled: true,
            subagent_max_rounds: 6,
            max_tool_rounds: 8,
            max_calls_per_round: 16,
            max_output_bytes: 32 * 1024,
            firecrawl_api_key: String::new(),
            question_timeout_secs: 120,
        }
    }
}

/// Memória persistente do assistente (`memory` tool + injeção no prompt).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiMemoryConfig {
    pub enabled: bool,
    /// Caminho do arquivo JSON (vazio = `$XDG_STATE_HOME/beca/ai/memory.json`).
    pub file: String,
    pub max_entries: usize,
    pub inject_max: usize,
}

impl Default for AiMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            file: String::new(),
            max_entries: 200,
            inject_max: 20,
        }
    }
}

/// Skills/playbooks em markdown (`skill` tool + catálogo no prompt).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSkillsConfig {
    pub enabled: bool,
    pub dirs: Vec<String>,
}

impl Default for AiSkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dirs: vec!["~/.config/beca/skills".into()],
        }
    }
}

/// Configuração do cliente MCP (Model Context Protocol).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AiMcpConfig {
    pub enabled: bool,
    pub startup_timeout_secs: u64,
    pub servers: BTreeMap<String, McpServerConfig>,
}

impl Default for AiMcpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            startup_timeout_secs: 5,
            servers: BTreeMap::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// Um servidor MCP via transporte stdio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `true` libera as tools do servidor sem confirmação; `false` pede sempre.
    pub trusted: bool,
    pub timeout_secs: u64,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            enabled: true,
            trusted: false,
            timeout_secs: 30,
        }
    }
}

/// Segredo configurável: valor explícito > variável de ambiente > arquivo
/// (`~/` expandido para `$HOME`). Nunca logar o resultado.
fn resolve_secret(explicit: &str, env_name: &str, file: &str) -> String {
    if !explicit.trim().is_empty() {
        return explicit.trim().to_string();
    }
    if !env_name.trim().is_empty()
        && let Ok(value) = std::env::var(env_name.trim())
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    if !file.trim().is_empty() {
        let raw = file.trim();
        let path = if let Some(rest) = raw.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .map(|home| home.join(rest))
        } else {
            Some(std::path::PathBuf::from(raw))
        };
        if let Some(path) = path
            && let Ok(value) = std::fs::read_to_string(path)
        {
            return value.trim().to_string();
        }
    }
    String::new()
}

impl AiModuleConfig {
    /// Chave efetiva: `api_key` explícita, senão a variável de `api_key_env`,
    /// senão o conteúdo de `api_key_file`.
    pub fn resolved_api_key(&self) -> String {
        let name = if self.api_key_env.trim().is_empty() {
            "BECA_AI_API_KEY"
        } else {
            self.api_key_env.trim()
        };
        resolve_secret(&self.api_key, name, &self.api_key_file)
    }

    /// Token efetivo do gateway: `gateway_token` > `gateway_token_env` >
    /// `gateway_token_file`.
    pub fn resolved_gateway_token(&self) -> String {
        let name = if self.gateway_token_env.trim().is_empty() {
            "GATEWAY_AUTH_TOKEN"
        } else {
            self.gateway_token_env.trim()
        };
        resolve_secret(&self.gateway_token, name, &self.gateway_token_file)
    }
}

impl Default for AiModuleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            url: "https://openrouter.ai/api/v1".into(),
            model: "openrouter/free".into(),
            fallback_models: Vec::new(),
            system_prompt: String::new(),
            max_messages: 40,
            api_key: String::new(),
            api_key_env: "OPENROUTER_API_KEY".into(),
            api_key_file: String::new(),
            tools: AiToolsConfig::default(),
            memory: AiMemoryConfig::default(),
            skills: AiSkillsConfig::default(),
            mcp: AiMcpConfig::default(),
            gateway_url: "ws://127.0.0.1:4097".into(),
            gateway_token: String::new(),
            gateway_token_env: "GATEWAY_AUTH_TOKEN".into(),
            gateway_token_file: String::new(),
            agent: "office/office-assistant".into(),
            model_provider: String::new(),
            model_id: String::new(),
            session_title: "Beca".into(),
            request_timeout_secs: 15,
            prompt_width: 900,
            prompt_height: 96,
            sidebar_width: 380,
            sidebar_height: 700,
            margin: 12,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceUiConfig {
    pub title: String,
    pub status_recording: String,
    pub status_transcribing: String,
    pub status_responding: String,
    pub status_speaking: String,
}

impl Default for VoiceUiConfig {
    fn default() -> Self {
        Self {
            title: "Voice Capture".into(),
            status_recording: "Recording...".into(),
            status_transcribing: "Transcribing...".into(),
            status_responding: "Thinking...".into(),
            status_speaking: "Speaking...".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub paths: BecaPaths,
    pub config: Config,
    pub theme: Theme,
    pub config_source: Option<PathBuf>,
    pub theme_source: Option<PathBuf>,
}

pub fn load_config(paths: &BecaPaths) -> (Config, Option<PathBuf>) {
    load_config_from(&paths.config_file)
}

pub fn load_config_from(path: &Path) -> (Config, Option<PathBuf>) {
    match fs::read_to_string(path) {
        Ok(s) => match toml::from_str::<Config>(&s) {
            Ok(cfg) => (cfg, Some(path.to_path_buf())),
            Err(_) => (Config::default(), None),
        },
        Err(_) => (Config::default(), None),
    }
}

pub fn apply_env(cfg: &mut Config) {
    if let Ok(v) = std::env::var("VOICE_DAEMON_URL")
        && !v.is_empty()
    {
        cfg.modules.voice.daemon_url = v;
    }
    if let Ok(v) = std::env::var("BECA_THEME")
        && !v.is_empty()
    {
        cfg.core.theme = v;
    }
    if let Ok(v) = std::env::var("BECA_LOG_LEVEL")
        && !v.is_empty()
    {
        cfg.core.log_level = v;
    }
}

pub fn load() -> Resolved {
    let paths = BecaPaths::resolve();
    load_with_paths(paths)
}

pub fn load_with_paths(paths: BecaPaths) -> Resolved {
    if let Err(e) = ensure_defaults_with_paths(&paths, false) {
        eprintln!("[beca][config] could not seed defaults: {e}");
    }
    let (mut config, config_source) = load_config(&paths);
    apply_env(&mut config);
    let (theme, theme_source) = load_theme(&paths, &config.core.theme);
    Resolved {
        paths,
        config,
        theme,
        config_source,
        theme_source,
    }
}

/// Persists `[modules.voice.wake].enabled` in the user's config file without
/// rewriting unrelated sections or comments.
pub fn set_voice_wake_enabled(enabled: bool) -> Result<(), String> {
    let paths = BecaPaths::resolve();
    set_voice_wake_enabled_in(&paths.config_file, enabled)
}

pub fn set_voice_wake_enabled_in(path: &Path, enabled: bool) -> Result<(), String> {
    let content = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let value = if enabled { "true" } else { "false" };
    let mut lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
    let mut section_start: Option<usize> = None;
    let mut section_end = lines.len();
    let mut in_wake = false;
    let mut replaced = false;

    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_wake {
                section_end = index;
                break;
            }
            if trimmed == "[modules.voice.wake]" {
                in_wake = true;
                section_start = Some(index);
            }
            continue;
        }
        if !in_wake {
            continue;
        }
        let after_key = trimmed
            .strip_prefix("enabled")
            .map(str::trim_start)
            .unwrap_or("");
        if after_key.starts_with('=') {
            lines[index] = format!("enabled = {value}");
            replaced = true;
            break;
        }
    }

    if section_start.is_some() {
        if !replaced {
            let insert_at = section_end.min(lines.len());
            lines.insert(insert_at, format!("enabled = {value}"));
        }
    } else {
        lines.push(String::new());
        lines.push("[modules.voice.wake]".into());
        lines.push(format!("enabled = {value}"));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Persiste a ativação/desativação de uma ferramenta de IA em
/// `[modules.ai.tools] disabled_tools`, preservando comentários e o restante
/// do arquivo.
pub fn set_ai_tool_enabled(tool: &str, enabled: bool) -> Result<(), String> {
    let paths = BecaPaths::resolve();
    set_ai_tool_enabled_in(&paths.config_file, tool, enabled)
}

pub fn set_ai_tool_enabled_in(path: &Path, tool: &str, enabled: bool) -> Result<(), String> {
    let tool = tool.trim();
    if tool.is_empty() {
        return Err("tool name must not be empty".into());
    }
    let content = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut doc = content
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("parse {}: {e}", path.display()))?;
    let modules = doc
        .as_table_mut()
        .entry("modules")
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or_else(|| "`modules` is not a table".to_string())?;
    let ai = modules
        .entry("ai")
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or_else(|| "`modules.ai` is not a table".to_string())?;
    let tools = ai
        .entry("tools")
        .or_insert(toml_edit::table())
        .as_table_mut()
        .ok_or_else(|| "`modules.ai.tools` is not a table".to_string())?;
    let disabled = tools
        .entry("disabled_tools")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| "`modules.ai.tools.disabled_tools` is not an array".to_string())?;
    let mut changed = false;
    if enabled {
        let before = disabled.len();
        disabled.retain(|value| value.as_str() != Some(tool));
        changed = disabled.len() != before;
    } else if !disabled.iter().any(|value| value.as_str() == Some(tool)) {
        disabled.push(tool);
        changed = true;
    }
    if changed {
        fs::write(path, doc.to_string()).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_wake_config_defaults_and_overrides() {
        let cfg = Config::default();
        assert!(!cfg.modules.voice.wake.enabled);
        assert_eq!(cfg.modules.voice.wake.phrase, "olá mefisto");
        assert_eq!(cfg.modules.voice.wake.followup_timeout_ms, 8000);

        let cfg: Config = toml::from_str(
            r#"
[modules.voice.wake]
enabled = true
phrase = "oi mefisto"
aliases = ["oi mefisto"]
followup_timeout_ms = 5000
"#,
        )
        .expect("wake config should parse");
        assert!(cfg.modules.voice.wake.enabled);
        assert_eq!(cfg.modules.voice.wake.phrase, "oi mefisto");
        assert_eq!(cfg.modules.voice.wake.aliases, vec!["oi mefisto"]);
        assert_eq!(cfg.modules.voice.wake.followup_timeout_ms, 5000);
    }

    #[test]
    fn ai_tools_mcp_memory_skills_config_parse() {
        let cfg: Config = toml::from_str(
            r#"
[modules.ai.tools]
web_search_provider = "brave"
web_search_api_key = "k"
web_max_results = 3
question_timeout_secs = 45
shell_sessions_enabled = false
patch_enabled = false
subagent_enabled = false
subagent_max_rounds = 2

[modules.ai.memory]
enabled = true
file = "~/mem.json"
max_entries = 10
inject_max = 4

[modules.ai.skills]
dirs = ["~/a", "~/b"]

[modules.ai.mcp]
startup_timeout_secs = 2

[modules.ai.mcp.servers.demo]
command = "echo"
args = ["hi"]
env = { FOO = "bar" }
trusted = true
timeout_secs = 9
"#,
        )
        .expect("config should parse");
        let ai = cfg.modules.ai;
        assert_eq!(ai.tools.web_search_provider, "brave");
        assert_eq!(ai.tools.web_max_results, 3);
        assert_eq!(ai.tools.question_timeout_secs, 45);
        assert!(!ai.tools.shell_sessions_enabled);
        assert!(!ai.tools.patch_enabled);
        assert!(!ai.tools.subagent_enabled);
        assert_eq!(ai.tools.subagent_max_rounds, 2);
        assert_eq!(ai.memory.file, "~/mem.json");
        assert_eq!(ai.memory.max_entries, 10);
        assert_eq!(ai.skills.dirs, vec!["~/a", "~/b"]);
        assert_eq!(ai.mcp.startup_timeout_secs, 2);
        let server = ai.mcp.servers.get("demo").expect("server");
        assert_eq!(server.command, "echo");
        assert!(server.enabled);
        assert!(server.trusted);
        assert_eq!(server.env.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(server.timeout_secs, 9);

        let defaults = AiModuleConfig::default();
        assert!(defaults.memory.enabled);
        assert!(defaults.skills.enabled);
        assert!(defaults.mcp.enabled);
        assert!(defaults.tools.web_search_provider == "auto");
        assert!(defaults.tools.shell_sessions_enabled);
        assert!(defaults.tools.patch_enabled);
        assert!(defaults.tools.subagent_enabled);
    }

    #[test]
    fn mcp_trusted_defaults_to_false() {
        let cfg: Config = toml::from_str(
            r#"
[modules.ai.mcp.servers.demo]
command = "echo"
args = ["hi"]
"#,
        )
        .expect("config should parse");
        let server = cfg.modules.ai.mcp.servers.get("demo").expect("server");
        // `trusted=false` por padrão: nunca executa sem confirmação.
        assert!(!server.trusted);
    }

    #[test]
    fn persist_voice_wake_toggles_existing_section() {
        let dir = std::env::temp_dir().join(format!("beca-config-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "[modules.voice]\nenabled = true\n\n[modules.voice.wake]\nphrase = \"oi\"\n\n[modules.ai]\nenabled = true\n",
        )
        .unwrap();
        set_voice_wake_enabled_in(&path, true).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[modules.voice.wake]"));
        assert!(text.contains("enabled = true"));
        assert!(text.contains("phrase = \"oi\""));
        assert!(text.contains("[modules.ai]\nenabled = true"));
        set_voice_wake_enabled_in(&path, false).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("enabled = false"));
        assert!(text.contains("phrase = \"oi\""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_voice_wake_appends_missing_section() {
        let dir =
            std::env::temp_dir().join(format!("beca-config-test-append-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        fs::write(&path, "[modules.voice]\nenabled = true\n").unwrap();
        set_voice_wake_enabled_in(&path, true).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[modules.voice.wake]\nenabled = true"));
        let parsed: Config = toml::from_str(&text).unwrap();
        assert!(parsed.modules.voice.wake.enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bar_sections_use_begin_center_end() {
        let cfg: Config = toml::from_str(
            r#"
[bar.top]
enabled = true
height = 40.0
background_opacity = 0.5
begin = ["cpu"]
center = ["clock"]
end = ["bluetooth"]

[bar.bottom]
enabled = false

[widget.clock]
format = "%H:%M:%S"

[widget.launcher]
label = ""
"#,
        )
        .expect("config should parse");

        let top = cfg.bar_config_for("top");
        assert!(top.enabled);
        assert_eq!(top.height, 40.0);
        assert_eq!(top.background_opacity, 0.5);
        let (begin, center, end) = top.resolved_layout();
        assert_eq!(begin, vec!["cpu".to_string()]);
        assert_eq!(center, vec!["clock".to_string()]);
        assert_eq!(end, vec!["bluetooth".to_string()]);

        let bottom = cfg.bar_config_for("bottom");
        assert!(!bottom.enabled);
        let (begin, center, end) = bottom.resolved_layout();
        assert_eq!(begin, vec!["launcher".to_string()]);
        assert!(center.is_empty());
        assert_eq!(
            end,
            vec![
                "volume-out".to_string(),
                "volume-in".to_string(),
                "network".to_string()
            ]
        );

        assert_eq!(cfg.widget.clock.format, "%H:%M:%S");
        assert_eq!(cfg.widget.launcher.label, "");
    }

    #[test]
    fn partial_bar_section_keeps_position_defaults() {
        let cfg: Config = toml::from_str(
            r#"
[bar.bottom]
background_opacity = 0.75
center = ["launcher"]
"#,
        )
        .expect("config should parse");

        let bottom = cfg.bar_config_for("bottom");
        assert_eq!(bottom.background_opacity, 0.75);
        let (begin, center, end) = bottom.resolved_layout();
        assert!(begin.is_empty());
        assert_eq!(center, vec!["launcher".to_string()]);
        assert!(end.is_empty());
    }

    #[test]
    fn omitted_sections_keep_historical_defaults() {
        let cfg = Config::default();
        let top = cfg.bar_config_for("top");
        let (begin, center, end) = top.resolved_layout();
        assert_eq!(
            begin,
            vec!["cpu".to_string(), "memory".to_string(), "disk".to_string()]
        );
        assert_eq!(
            center,
            vec![
                "clock".to_string(),
                "conversation".to_string(),
                "alerts".to_string()
            ]
        );
        assert_eq!(end, vec!["bluetooth".to_string()]);

        let bottom = cfg.bar_config_for("bottom");
        let (begin, center, end) = bottom.resolved_layout();
        assert_eq!(begin, vec!["launcher".to_string()]);
        assert!(center.is_empty());
        assert_eq!(
            end,
            vec![
                "volume-out".to_string(),
                "volume-in".to_string(),
                "network".to_string()
            ]
        );
        assert_eq!(cfg.widget.clock.format, "%H:%M");
        assert_eq!(cfg.widget.launcher.label, "Apps");
    }

    #[test]
    fn desktop_tools_config_defaults_and_overrides() {
        let cfg = Config::default();
        assert!(cfg.modules.ai.tools.desktop_enabled);
        assert!(cfg.modules.ai.tools.clipboard_read_ask);
        assert!(cfg.modules.ai.tools.disabled_tools.is_empty());

        let cfg: Config = toml::from_str(
            r#"
[modules.ai.tools]
desktop_enabled = false
clipboard_read_ask = false
disabled_tools = ["shell", "web_fetch"]
"#,
        )
        .expect("desktop config should parse");
        assert!(!cfg.modules.ai.tools.desktop_enabled);
        assert!(!cfg.modules.ai.tools.clipboard_read_ask);
        assert_eq!(
            cfg.modules.ai.tools.disabled_tools,
            vec!["shell".to_string(), "web_fetch".to_string()]
        );
    }

    #[test]
    fn gateway_config_defaults_and_legacy_compat() {
        let ai = AiModuleConfig::default();
        assert_eq!(ai.gateway_url, "ws://127.0.0.1:4097");
        assert_eq!(ai.gateway_token_env, "GATEWAY_AUTH_TOKEN");
        assert_eq!(ai.agent, "office/office-assistant");
        assert_eq!(ai.session_title, "Beca");
        assert_eq!(ai.request_timeout_secs, 15);
        assert!(ai.model_provider.is_empty());
        assert!(ai.model_id.is_empty());

        // Configs antigas continuam desserializando sem erro.
        let cfg: Config = toml::from_str(
            r#"
[modules.ai]
url = "http://127.0.0.1:8787"
model = "openrouter/free"
api_key_env = "OPENROUTER_API_KEY"
fallback_models = ["outro/modelo"]
"#,
        )
        .expect("legacy [modules.ai] should still parse");
        assert_eq!(cfg.modules.ai.url, "http://127.0.0.1:8787");
        assert_eq!(cfg.modules.ai.fallback_models, vec!["outro/modelo"]);
        assert_eq!(cfg.modules.ai.gateway_url, "ws://127.0.0.1:4097");
    }

    #[test]
    fn gateway_config_overrides() {
        let cfg: Config = toml::from_str(
            r#"
[modules.ai]
gateway_url = "ws://10.0.0.2:4097"
gateway_token_env = "BECA_TEST_GATEWAY_TOKEN"
agent = "office/outro"
model_provider = "openrouter"
model_id = "anthropic/claude"
session_title = "Beca Teste"
request_timeout_secs = 25
"#,
        )
        .expect("gateway config should parse");
        let ai = cfg.modules.ai;
        assert_eq!(ai.gateway_url, "ws://10.0.0.2:4097");
        assert_eq!(ai.gateway_token_env, "BECA_TEST_GATEWAY_TOKEN");
        assert_eq!(ai.agent, "office/outro");
        assert_eq!(ai.model_provider, "openrouter");
        assert_eq!(ai.model_id, "anthropic/claude");
        assert_eq!(ai.session_title, "Beca Teste");
        assert_eq!(ai.request_timeout_secs, 25);
    }

    #[test]
    fn resolved_gateway_token_precedence_and_file() {
        let dir = std::env::temp_dir().join(format!("beca-gateway-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("gateway.key");
        std::fs::write(&file, "token-do-arquivo\n").unwrap();
        let env_name = "BECA_TEST_GATEWAY_TOKEN_PRECEDENCE";

        let cfg = AiModuleConfig {
            gateway_token_env: env_name.into(),
            gateway_token_file: file.to_string_lossy().into_owned(),
            ..AiModuleConfig::default()
        };
        assert_eq!(cfg.resolved_gateway_token(), "token-do-arquivo");

        unsafe { std::env::set_var(env_name, "token-do-env") };
        assert_eq!(cfg.resolved_gateway_token(), "token-do-env");

        let cfg_explicit = AiModuleConfig {
            gateway_token: " token-explicito ".into(),
            ..cfg.clone()
        };
        assert_eq!(cfg_explicit.resolved_gateway_token(), "token-explicito");
        unsafe { std::env::remove_var(env_name) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_ai_tool_enabled_persists_without_losing_comments() {
        let base = std::env::temp_dir().join(format!("beca-ai-tool-toggle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join("config.toml");
        std::fs::write(
            &path,
            r#"# top comment
[modules.ai.tools]
enabled = true # keep me
scope = "home"

[modules.ai.memory]
enabled = true
"#,
        )
        .unwrap();

        set_ai_tool_enabled_in(&path, "shell", false).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# top comment"));
        assert!(saved.contains("enabled = true # keep me"));
        assert!(saved.contains("disabled_tools = ["));

        let parsed: Config = toml::from_str(&saved).unwrap();
        assert_eq!(parsed.modules.ai.tools.disabled_tools, vec!["shell"]);
        assert!(parsed.modules.ai.memory.enabled);

        // Idempotente: desativar de novo não duplica.
        set_ai_tool_enabled_in(&path, "shell", false).unwrap();
        let parsed: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.modules.ai.tools.disabled_tools, vec!["shell"]);

        set_ai_tool_enabled_in(&path, "shell", true).unwrap();
        let parsed: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(parsed.modules.ai.tools.disabled_tools.is_empty());

        set_ai_tool_enabled_in(&path, "web_fetch", false).unwrap();
        let parsed: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed.modules.ai.tools.disabled_tools, vec!["web_fetch"]);

        let _ = std::fs::remove_dir_all(&base);
    }
}

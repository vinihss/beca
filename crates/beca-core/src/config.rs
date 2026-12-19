use beca_widgets::WidgetId;
use serde::{Deserialize, Serialize};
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

    pub respond_command: String,

    pub tts_command: String,

    pub respond_stream: bool,

    pub llm_url: String,

    pub llm_model: String,
    pub ui: VoiceUiConfig,
    pub wake: VoiceWakeConfig,
}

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
    pub url: String,
    pub model: String,
    pub system_prompt: String,
    pub max_messages: usize,
    pub prompt_width: u32,
    pub prompt_height: u32,
    pub sidebar_width: u32,
    pub sidebar_height: u32,
    pub margin: u32,
}

impl Default for AiModuleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            url: "http://127.0.0.1:8787".into(),
            model: "openrouter/openrouter/free".into(),
            system_prompt: String::new(),
            max_messages: 40,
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
}

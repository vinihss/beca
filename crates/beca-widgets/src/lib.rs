//! Shared widget data providers and actions for the Beca bar.
//!
//! This crate owns the system-facing code behind bar widgets: reading clocks,
//! volume, network, stats and notification counts, plus the matching actions.
//! It has no dependency on either renderer, so `beca-bar` (window fallback)
//! and `beca-layer-shell` can use the same implementations without duplicating
//! them.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Canonical widget names accepted in bar layout lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetId {
    Launcher,
    Clock,
    Conversation,
    VolumeOut,
    VolumeIn,
    Network,
    Alerts,
    Bluetooth,
    Cpu,
    Memory,
    Disk,
    Workspaces,
    Package,
}

impl WidgetId {
    /// Every widget id in canonical layout order.
    pub const ALL: [Self; 13] = [
        Self::Launcher,
        Self::Clock,
        Self::Conversation,
        Self::VolumeOut,
        Self::VolumeIn,
        Self::Network,
        Self::Alerts,
        Self::Bluetooth,
        Self::Cpu,
        Self::Memory,
        Self::Disk,
        Self::Workspaces,
        Self::Package,
    ];

    fn index(self) -> usize {
        match self {
            Self::Launcher => 0,
            Self::Clock => 1,
            Self::Conversation => 2,
            Self::VolumeOut => 3,
            Self::VolumeIn => 4,
            Self::Network => 5,
            Self::Alerts => 6,
            Self::Bluetooth => 7,
            Self::Cpu => 8,
            Self::Memory => 9,
            Self::Disk => 10,
            Self::Workspaces => 11,
            Self::Package => 12,
        }
    }

    /// Parses a configured name, accepting the same aliases as before.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "launcher" | "apps" | "app" => Some(Self::Launcher),
            "clock" | "time" => Some(Self::Clock),
            "conversation" | "voice-live" | "voicelive" | "live" | "voice" => {
                Some(Self::Conversation)
            }
            "volume-out" | "volume_out" | "audio-out" | "output" | "sink" => Some(Self::VolumeOut),
            "volume-in" | "volume_in" | "audio-in" | "input" | "source" | "mic" => {
                Some(Self::VolumeIn)
            }
            "network" | "net" | "wifi" | "ethernet" => Some(Self::Network),
            "alerts" | "notifications" | "notif" => Some(Self::Alerts),
            "bluetooth" | "bt" => Some(Self::Bluetooth),
            "cpu" => Some(Self::Cpu),
            "memory" | "mem" | "ram" => Some(Self::Memory),
            "disk" | "storage" | "fs" => Some(Self::Disk),
            "package" => Some(Self::Package),
            "workspaces" => Some(Self::Workspaces),
            _ => None,
        }
    }

    /// Returns the canonical name used in resolved layouts.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Clock => "clock",
            Self::Conversation => "conversation",
            Self::VolumeOut => "volume-out",
            Self::VolumeIn => "volume-in",
            Self::Network => "network",
            Self::Alerts => "alerts",
            Self::Bluetooth => "bluetooth",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Disk => "disk",
            Self::Workspaces => "workspaces",
            Self::Package => "package",
        }
    }
}

/// Runs a helper capturing stdout, killing it once `timeout` elapses.
///
/// Widget sampling runs on the bar's UI thread, so a helper stuck on a stalled
/// service must never block rendering. `bluetoothctl`, for example, waits for
/// D-Bus to activate `bluetoothd`; right after boot that activation can take
/// tens of seconds, which used to freeze the bar before its layer surface was
/// even mapped.
///
/// Returns `(success, stdout)`; `None` means the helper could not be spawned or
/// had to be killed.
fn run_capture(program: &str, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                if let Some(mut pipe) = child.stdout.take() {
                    let _ = pipe.read_to_string(&mut stdout);
                }
                return Some((status.success(), stdout));
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

pub fn format_clock(format: &str) -> String {
    let out = Command::new("date").arg(format!("+{}", format)).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => "--:--".to_string(),
    }
}

#[derive(Clone, Debug)]
pub struct VolumeInfo {
    pub text: String,
    pub muted: bool,
}

pub fn read_volume_wpctl(target: &str) -> Option<VolumeInfo> {
    let (ok, s) = run_capture("wpctl", &["get-volume", target], Duration::from_secs(1))?;
    if !ok {
        return None;
    }

    let muted = s.contains("[MUTED]");
    let vol = s
        .split_whitespace()
        .find_map(|part| part.parse::<f32>().ok())
        .unwrap_or(0.0);
    let pct = (vol * 100.0).round().clamp(0.0, 999.0) as i32;
    Some(VolumeInfo {
        text: format!("{pct}%"),
        muted,
    })
}

pub fn read_volume_pactl(target: &str) -> Option<VolumeInfo> {
    let (cmd_target, mute_flag) = if target == "@DEFAULT_AUDIO_SINK@" {
        ("@DEFAULT_SINK@", "get-sink-mute")
    } else {
        ("@DEFAULT_SOURCE@", "get-source-mute")
    };
    let volume_cmd = if target == "@DEFAULT_AUDIO_SINK@" {
        "get-sink-volume"
    } else {
        "get-source-volume"
    };
    let (ok, vs) = run_capture("pactl", &[volume_cmd, cmd_target], Duration::from_secs(1))?;
    if !ok {
        return None;
    }
    let pct = vs
        .split('%')
        .next()
        .and_then(|head| head.split_whitespace().last())
        .and_then(|n| n.parse::<i32>().ok())
        .unwrap_or(0);
    let muted = run_capture("pactl", &[mute_flag, cmd_target], Duration::from_secs(1))
        .map(|(_, out)| out.contains("yes"))
        .unwrap_or(false);
    Some(VolumeInfo {
        text: format!("{pct}%"),
        muted,
    })
}

pub fn read_volume(target: &str) -> VolumeInfo {
    read_volume_wpctl(target)
        .or_else(|| read_volume_pactl(target))
        .unwrap_or(VolumeInfo {
            text: "--%".to_string(),
            muted: false,
        })
}

pub fn adjust_volume_wpctl(target: &str, up: bool) -> bool {
    let step = if up { "5%+" } else { "5%-" };
    Command::new("wpctl")
        .args(["set-volume", "-l", "1.5", target, step])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn adjust_volume_pactl(target: &str, up: bool) -> bool {
    let (cmd, t) = if target == "@DEFAULT_AUDIO_SINK@" {
        ("set-sink-volume", "@DEFAULT_SINK@")
    } else {
        ("set-source-volume", "@DEFAULT_SOURCE@")
    };
    let step = if up { "+5%" } else { "-5%" };
    Command::new("pactl")
        .args([cmd, t, step])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn adjust_volume(target: &str, up: bool) {
    if !adjust_volume_wpctl(target, up) {
        let _ = adjust_volume_pactl(target, up);
    }
}

pub fn read_network() -> String {
    if let Some((true, s)) = run_capture(
        "nmcli",
        &["-t", "-f", "TYPE,STATE,CONNECTION", "device"],
        Duration::from_secs(2),
    ) {
        for line in s.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 3 && parts[1] == "connected" {
                let name = parts[2];
                if !name.is_empty() && name != "--" {
                    let short = if name.chars().count() > 12 {
                        name.chars().take(12).collect::<String>() + "…"
                    } else {
                        name.to_string()
                    };
                    return short;
                }
            }
        }
        for line in s.lines() {
            let parts: Vec<&str> = line.split(':').collect();
            if parts.len() >= 2 && parts[1] == "connected" {
                return "on".into();
            }
        }
    }
    if let Some((true, s)) =
        run_capture("ip", &["-o", "link", "show", "up"], Duration::from_secs(1))
        && s.lines().any(|l| !l.contains("lo:"))
    {
        return "on".into();
    }
    "off".into()
}

/// Bluetooth state pill.
///
/// The read is cached and refreshed on a detached thread: `bluetoothctl` blocks
/// while D-Bus activates `bluetoothd` (tens of seconds right after boot), and
/// sampling that synchronously kept the bar from ever mapping its layer
/// surface. Until the first refresh lands the pill shows `--`.
pub fn read_bluetooth() -> String {
    let Ok(mut cache) = bluetooth_cache().lock() else {
        return "--".to_string();
    };
    let stale = cache
        .checked
        .is_none_or(|checked| checked.elapsed() >= BLUETOOTH_TTL);
    let text = cache.text.clone();
    if stale && !cache.refreshing {
        cache.refreshing = true;
        drop(cache);
        std::thread::spawn(refresh_bluetooth_cache);
    }
    text
}

const BLUETOOTH_TTL: Duration = Duration::from_secs(5);

struct BluetoothCache {
    text: String,
    checked: Option<Instant>,
    refreshing: bool,
}

fn bluetooth_cache() -> &'static Mutex<BluetoothCache> {
    static CACHE: OnceLock<Mutex<BluetoothCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(BluetoothCache {
            text: "--".to_string(),
            checked: None,
            refreshing: false,
        })
    })
}

fn refresh_bluetooth_cache() {
    let text = query_bluetooth();
    let Ok(mut cache) = bluetooth_cache().lock() else {
        return;
    };
    if let Some(text) = text {
        cache.text = text;
    }
    cache.checked = Some(Instant::now());
    cache.refreshing = false;
}

fn query_bluetooth() -> Option<String> {
    let (ok, s) = run_capture("bluetoothctl", &["show"], Duration::from_secs(3))?;
    if !ok {
        return Some("--".into());
    }
    let powered = s.lines().any(|l| l.trim() == "Powered: yes");
    if !powered {
        return Some("off".into());
    }
    if let Some((_, devices)) = run_capture(
        "bluetoothctl",
        &["devices", "Connected"],
        Duration::from_secs(2),
    ) {
        let count = devices.lines().filter(|l| !l.trim().is_empty()).count();
        if count > 0 {
            return Some(count.to_string());
        }
    }
    Some("on".into())
}

pub fn toggle_volume_mute(target: &str) {
    if !Command::new("wpctl")
        .args(["set-mute", target, "toggle"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
    {
        let (cmd, t) = if target == "@DEFAULT_AUDIO_SINK@" {
            ("set-sink-mute", "@DEFAULT_SINK@")
        } else {
            ("set-source-mute", "@DEFAULT_SOURCE@")
        };
        let _ = Command::new("pactl").args([cmd, t, "toggle"]).status();
    }
}

/// Spawns a helper process and reaps it on a detached thread.
///
/// Widget actions launch short-lived helpers (launcher, panels, OSDs). Dropping
/// the `Child` would leave a zombie until the bar exits, so wait for it off the
/// UI thread instead of blocking the bar.
fn spawn_reaping(child: Child) {
    std::thread::spawn(move || {
        let mut child = child;
        let _ = child.wait();
    });
}

pub fn open_network_panel() {
    match Command::new("nm-connection-editor").spawn() {
        Ok(child) => spawn_reaping(child),
        Err(_) => {
            if let Ok(child) = Command::new("nm-applet").spawn() {
                spawn_reaping(child);
            }
        }
    }
}

pub fn open_bluetooth_panel() {
    if let Ok(child) = Command::new("blueman-manager").spawn() {
        spawn_reaping(child);
    }
}

pub fn open_alerts_panel() {
    if let Ok(child) = Command::new("swaync-client").args(["-t", "-sw"]).spawn() {
        spawn_reaping(child);
        return;
    }
    if let Ok(child) = Command::new("dunstctl").args(["history-pop"]).spawn() {
        spawn_reaping(child);
    }
}

pub fn read_alerts() -> String {
    if let Some((true, s)) = run_capture("swaync-client", &["-c"], Duration::from_secs(1)) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    if let Some((true, s)) = run_capture("makoctl", &["list"], Duration::from_secs(1)) {
        let count = s.matches("\n\n").count() + if s.trim().is_empty() { 0 } else { 1 };
        return count.to_string();
    }
    if let Some((true, s)) =
        run_capture("dunstctl", &["count", "displayed"], Duration::from_secs(1))
    {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "0".into()
}

pub fn read_cpu() -> String {
    static PREV: std::sync::OnceLock<Mutex<(u64, u64)>> = std::sync::OnceLock::new();
    let lock = PREV.get_or_init(|| Mutex::new((0, 0)));
    let Ok(content) = std::fs::read_to_string("/proc/stat") else {
        return "--%".into();
    };
    let Some(line) = content.lines().next() else {
        return "--%".into();
    };
    let nums: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|n| n.parse().ok())
        .collect();
    if nums.len() < 4 {
        return "--%".into();
    }
    let idle = nums.get(3).copied().unwrap_or(0) + nums.get(4).copied().unwrap_or(0);
    let total: u64 = nums.iter().sum();
    let mut prev = match lock.lock() {
        Ok(g) => g,
        Err(_) => return "--%".into(),
    };
    let (pt, pi) = *prev;
    *prev = (total, idle);
    if pt == 0 || total <= pt {
        return "--%".into();
    }
    let dt = total - pt;
    let di = idle.saturating_sub(pi);
    let usage = ((dt.saturating_sub(di)) as f64 / dt as f64 * 100.0)
        .round()
        .clamp(0.0, 100.0) as i64;
    format!("{usage}%")
}

pub fn read_memory() -> String {
    let Ok(content) = std::fs::read_to_string("/proc/meminfo") else {
        return "--%".into();
    };
    let mut total: u64 = 0;
    let mut avail: u64 = 0;
    for line in content.lines() {
        if line.starts_with("MemTotal:") {
            total = line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        } else if line.starts_with("MemAvailable:") {
            avail = line
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    if total == 0 {
        return "--%".into();
    }
    let used = total.saturating_sub(avail);
    let pct = (used as f64 / total as f64 * 100.0)
        .round()
        .clamp(0.0, 100.0) as i64;
    format!("{pct}%")
}

pub fn read_disk() -> String {
    let out = Command::new("df").args(["-h", "/"]).output();
    if let Ok(o) = out
        && o.status.success()
    {
        let s = String::from_utf8_lossy(&o.stdout);
        if let Some(line) = s.lines().nth(1)
            && let Some(pct) = line.split_whitespace().nth(4)
        {
            return pct.to_string();
        }
    }
    "--%".into()
}

/// Sends a raw command to the Hyprland request socket.
///
/// Using the socket directly avoids spawning `hyprctl` on every poll, which
/// matters because workspace state is refreshed frequently.
fn hyprland_request(command: &str) -> Option<String> {
    let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let socket = runtime.join("hypr").join(signature).join(".socket.sock");
    let mut stream = UnixStream::connect(&socket).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(800)))
        .ok()?;
    stream
        .set_write_timeout(Some(Duration::from_millis(800)))
        .ok()?;
    stream.write_all(command.as_bytes()).ok()?;
    // Hyprland treats a trailing newline as part of the request and rejects it;
    // half-close the write side so the compositor knows the command is complete.
    stream.shutdown(std::net::Shutdown::Write).ok()?;
    let mut out = String::new();
    stream.read_to_string(&mut out).ok()?;
    // Hyprland answers rejected commands with `error: ...`; callers that run
    // dispatchers must check the reply instead of treating it as output.
    (!out.trim().is_empty()).then_some(out)
}

/// Runs a Hyprland dispatcher and reports whether the compositor accepted it.
///
/// Hyprland 0.57+ parses dispatchers as Lua (`hl.dsp.*`), so callers use the
/// Lua form first and fall back to the legacy dispatcher names for older
/// compositors.
fn hyprland_dispatch(dispatcher: &str) -> bool {
    if hyprland_request(&format!("dispatch {dispatcher}")).is_some_and(|reply| reply.trim() == "ok")
    {
        return true;
    }
    Command::new("hyprctl")
        .args(["dispatch", dispatcher])
        .output()
        .map(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "ok")
        .unwrap_or(false)
}

/// Runs a JSON query against Hyprland (`j/workspaces`, `j/monitors`, ...).
fn hyprland_json(command: &str) -> Option<serde_json::Value> {
    if let Some(raw) = hyprland_request(&format!("j/{command}"))
        && let Ok(value) = serde_json::from_str(&raw)
    {
        return Some(value);
    }
    let out = Command::new("hyprctl")
        .args(["-j", command])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
}

/// Parses Hyprland's `workspaces` and `monitors` JSON into render-ready views.
///
/// A workspace gets a pill when it has windows or when a monitor is currently
/// showing it, so empty workspaces open on eDP/HDMI stay visible. `active`
/// marks workspaces shown on any monitor; `focused` marks the ones shown on
/// the focused monitor, letting renderers use three distinct colors.
fn workspaces_from_json(
    workspaces: &serde_json::Value,
    monitors: &serde_json::Value,
) -> Vec<WorkspaceInfo> {
    let Some(workspaces) = workspaces.as_array() else {
        return Vec::new();
    };

    let active_ids = active_workspace_ids(monitors);
    let active_specials = visible_special_workspaces(monitors);
    let focused_id = focused_active_workspace_id(monitors);
    let focused_special = focused_special_workspace_name(monitors);

    let mut items: Vec<WorkspaceInfo> = workspaces
        .iter()
        .filter_map(|workspace| {
            let name = workspace.get("name")?.as_str()?.to_string();
            // Special workspaces omit `id` from Hyprland's JSON.
            let id = workspace
                .get("id")
                .and_then(|id| id.as_i64())
                .map(|id| id as i32)
                .unwrap_or(-1);
            let windows = workspace
                .get("windows")
                .and_then(|windows| windows.as_i64())
                .unwrap_or(0);
            let special = name.starts_with("special:");
            let active = if special {
                active_specials.iter().any(|special| special == &name)
            } else {
                active_ids.contains(&id)
            };
            let focused = if special {
                focused_special.as_deref() == Some(name.as_str())
            } else {
                focused_id == Some(id as i64)
            };
            // Hide workspaces that are neither occupied nor open anywhere:
            // hidden scratchpads are permanent but should not leave a pill.
            if !active && (special || windows <= 0) {
                return None;
            }
            let label = name.strip_prefix("special:").unwrap_or(&name).to_string();
            Some(WorkspaceInfo {
                id,
                name,
                label,
                active,
                focused,
                occupied: windows > 0 || active,
                special,
            })
        })
        .collect();

    items.sort_by_key(|workspace| (workspace.special, workspace.id));
    items
}

fn focused_monitor(monitors: &serde_json::Value) -> Option<&serde_json::Value> {
    let monitors = monitors.as_array()?;
    monitors
        .iter()
        .find(|monitor| {
            monitor
                .get("focused")
                .and_then(|value| value.as_bool())
                .unwrap_or(false)
        })
        .or_else(|| monitors.first())
}

fn focused_active_workspace_id(monitors: &serde_json::Value) -> Option<i64> {
    focused_monitor(monitors)
        .and_then(|monitor| monitor.get("activeWorkspace"))
        .and_then(|active| active.get("id"))
        .and_then(|id| id.as_i64())
}

/// Normal workspaces currently shown on any monitor.
fn active_workspace_ids(monitors: &serde_json::Value) -> Vec<i32> {
    let Some(monitors) = monitors.as_array() else {
        return Vec::new();
    };
    monitors
        .iter()
        .filter_map(|monitor| {
            monitor
                .get("activeWorkspace")
                .and_then(|active| active.get("id"))
                .and_then(|id| id.as_i64())
                .map(|id| id as i32)
        })
        .collect()
}

/// Special workspaces currently visible on any monitor.
fn visible_special_workspaces(monitors: &serde_json::Value) -> Vec<String> {
    let Some(monitors) = monitors.as_array() else {
        return Vec::new();
    };
    monitors
        .iter()
        .filter_map(|monitor| {
            monitor
                .get("specialWorkspace")
                .and_then(|special| special.get("name"))
                .and_then(|name| name.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        })
        .collect()
}

fn focused_special_workspace_name(monitors: &serde_json::Value) -> Option<String> {
    focused_monitor(monitors)
        .and_then(|monitor| monitor.get("specialWorkspace"))
        .and_then(|special| special.get("name"))
        .and_then(|name| name.as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// Reads the current Hyprland workspaces, sorted for display in the bar.
///
/// Returns an empty list when Hyprland is unavailable, so renderers simply
/// hide the widget instead of failing.
pub fn read_workspaces() -> WorkspacesInfo {
    let Some(workspaces) = hyprland_json("workspaces") else {
        return WorkspacesInfo::default();
    };
    let monitors = hyprland_json("monitors").unwrap_or(serde_json::Value::Null);
    WorkspacesInfo {
        items: workspaces_from_json(&workspaces, &monitors),
    }
}

/// Escapes a value so it can be embedded in a Lua string literal.
fn lua_string(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Switches to a workspace by its Hyprland name (e.g. `1` or `special:magic`).
///
/// Special workspaces are toggled, matching how Hyprland exposes scratchpads.
pub fn switch_workspace(name: &str) {
    if let Some(special) = name.strip_prefix("special:") {
        if hyprland_dispatch(&format!(
            "hl.dsp.workspace.toggle_special(\"{}\")",
            lua_string(special)
        )) {
            return;
        }
        hyprland_dispatch(&format!("togglespecialworkspace {special}"));
        return;
    }

    if hyprland_dispatch(&format!(
        "hl.dsp.focus({{ workspace = \"{}\" }})",
        lua_string(name)
    )) {
        return;
    }
    hyprland_dispatch(&format!("workspace {name}"));
}

/// Cycles to the next/previous workspace relative to the focused one.
pub fn cycle_workspace(up: bool) {
    let target = if up { "e+1" } else { "e-1" };
    if hyprland_dispatch(&format!("hl.dsp.focus({{ workspace = \"{target}\" }})")) {
        return;
    }
    hyprland_dispatch(&format!("workspace {target}"));
}

/// Marks `name` as the focused workspace, keeping it occupied.
///
/// Other monitors keep their own active workspace; only the previously focused
/// one stops being marked as active/focused.
pub fn mark_workspace_active(info: &mut WorkspacesInfo, name: &str) {
    for workspace in info.items.iter_mut() {
        if workspace.focused {
            workspace.focused = false;
            workspace.active = false;
        }
    }
    if let Some(workspace) = info
        .items
        .iter_mut()
        .find(|workspace| workspace.name == name)
    {
        workspace.active = true;
        workspace.focused = true;
        workspace.occupied = true;
    }
}

/// Cached package update count so the bar never blocks on network checks.
#[derive(Debug)]
struct PackageCache {
    text: String,
    checked: Option<Instant>,
    refreshing: bool,
}

fn package_cache() -> &'static Mutex<PackageCache> {
    static CACHE: OnceLock<Mutex<PackageCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(PackageCache {
            text: "--".to_string(),
            checked: None,
            refreshing: false,
        })
    })
}

const PACKAGE_TTL: Duration = Duration::from_secs(15 * 60);

/// Returns the cached package update count, refreshing it in the background.
pub fn read_package_updates() -> String {
    let Ok(mut cache) = package_cache().lock() else {
        return "--".to_string();
    };
    let stale = cache
        .checked
        .is_none_or(|checked| checked.elapsed() >= PACKAGE_TTL);
    let text = cache.text.clone();
    if stale && !cache.refreshing {
        cache.refreshing = true;
        drop(cache);
        std::thread::spawn(refresh_package_cache);
    }
    text
}

/// Forces a refresh of the package update count in the background.
pub fn refresh_package_updates() {
    let Ok(mut cache) = package_cache().lock() else {
        return;
    };
    if cache.refreshing {
        return;
    }
    cache.refreshing = true;
    drop(cache);
    std::thread::spawn(refresh_package_cache);
}

fn refresh_package_cache() {
    let text = query_package_updates();
    let Ok(mut cache) = package_cache().lock() else {
        return;
    };
    if let Some(text) = text {
        cache.text = text;
    }
    cache.checked = Some(Instant::now());
    cache.refreshing = false;
}

fn query_package_updates() -> Option<String> {
    run_package_count("checkupdates", &[], Duration::from_secs(20))
        .or_else(|| run_package_count("pacman", &["-Qu"], Duration::from_secs(5)))
        .map(|count| count.to_string())
}

fn run_package_count(program: &str, args: &[&str], timeout: Duration) -> Option<usize> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                if let Some(mut pipe) = child.stdout.take() {
                    let _ = pipe.read_to_string(&mut stdout);
                }
                let count = stdout
                    .lines()
                    .filter(|line| !line.trim().is_empty())
                    .count();
                let exit_code = status.code();
                let usable = status.success() || exit_code == Some(2) || count > 0;
                return usable.then_some(count);
            }
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => return None,
        }
    }
}

/// Toggles the voice widget: signals the running session to quit, or
/// starts a new local `voice:show` child and keeps its handle in `slot`.
///
/// `voice:converse` não existe como comando standalone; `voice:show` é o
/// módulo de voz disponível (abre a janela de captura de voz via layer-shell).
pub fn converse_spawn_or_signal(slot: &Mutex<Option<Child>>) -> bool {
    let mut slot = match slot.lock() {
        Ok(s) => s,
        Err(_) => return false,
    };
    let mut alive = false;
    if let Some(child) = slot.as_mut() {
        match child.try_wait() {
            Ok(None) => alive = true,
            Ok(Some(_)) => {
                *slot = None;
            }
            Err(_) => alive = true,
        }
    }
    if alive {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
            let path = PathBuf::from(dir).join("beca").join("converse.ctl");
            if let Ok(mut s) = UnixStream::connect(&path) {
                let _ = s.write_all(b"quit\n");
            } else {
                eprintln!("[beca-bar] voice ctl unreachable: {}", path.display());
            }
        }
        return false;
    }

    if let Ok(exe) = std::env::current_exe() {
        let child = Command::new(exe)
            .env("BECA_NO_DAEMON", "1")
            .arg("mod")
            .arg("--local")
            .arg("voice:show")
            .spawn();
        match child {
            Ok(c) => {
                *slot = Some(c);
                return true;
            }
            Err(e) => eprintln!("[beca-bar] failed to spawn voice:show: {e}"),
        }
    }
    false
}

/// A single Hyprland workspace as shown by the bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceInfo {
    /// Numeric Hyprland workspace id (negative for special workspaces).
    pub id: i32,
    /// Raw workspace name (`1`, `special:magic`, ...).
    pub name: String,
    /// Short label shown in the pill.
    pub label: String,
    /// The workspace is currently shown on some monitor.
    pub active: bool,
    /// The workspace is shown on the focused monitor.
    pub focused: bool,
    /// The workspace has windows or is currently shown.
    pub occupied: bool,
    /// The workspace is a special (scratchpad) workspace.
    pub special: bool,
}

/// Workspace list shared by both bar renderers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspacesInfo {
    pub items: Vec<WorkspaceInfo>,
}

/// A value written by a widget source to a renderer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WidgetValue {
    Text(String),
    Muted(bool),
    Active(bool),
    Workspaces(WorkspacesInfo),
}

/// Renderer-agnostic batch of widget changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WidgetUpdate {
    values: Vec<(WidgetId, WidgetValue)>,
}

impl WidgetUpdate {
    pub fn text(id: WidgetId, text: impl Into<String>) -> Self {
        Self::default().with(id, WidgetValue::Text(text.into()))
    }

    pub fn muted(id: WidgetId, muted: bool) -> Self {
        Self::default().with(id, WidgetValue::Muted(muted))
    }

    pub fn active(id: WidgetId, active: bool) -> Self {
        Self::default().with(id, WidgetValue::Active(active))
    }

    pub fn volume(id: WidgetId, info: VolumeInfo) -> Self {
        Self::default()
            .with(id, WidgetValue::Text(info.text))
            .with(id, WidgetValue::Muted(info.muted))
    }

    pub fn workspaces(id: WidgetId, info: WorkspacesInfo) -> Self {
        Self::default().with(id, WidgetValue::Workspaces(info))
    }

    /// Appends another value to this update.
    pub fn with(mut self, id: WidgetId, value: WidgetValue) -> Self {
        self.values.push((id, value));
        self
    }

    /// Writes every value through `sink`.
    pub fn apply<S: WidgetSink>(&self, sink: &S) {
        for (id, value) in &self.values {
            match value {
                WidgetValue::Text(text) => sink.set_text(*id, text),
                WidgetValue::Muted(muted) => sink.set_muted(*id, *muted),
                WidgetValue::Active(active) => sink.set_active(*id, *active),
                WidgetValue::Workspaces(info) => sink.set_workspaces(*id, info),
            }
        }
    }
}

/// Minimal renderer contract used by the widget controller.
///
/// Both bar renderers implement this trait; neither needs to know where the
/// data came from or which command produced it.
pub trait WidgetSink {
    fn set_visible(&self, id: WidgetId, visible: bool);
    fn set_section(&self, id: WidgetId, section: &'static str);
    fn set_text(&self, id: WidgetId, text: &str);
    fn set_muted(&self, id: WidgetId, muted: bool);
    fn set_active(&self, id: WidgetId, active: bool);
    /// Writes the workspace list. Renderers without workspace support keep the
    /// default no-op implementation.
    fn set_workspaces(&self, _id: WidgetId, _info: &WorkspacesInfo) {}
}

/// Resolved layout for widget ids.
#[derive(Clone, Debug, Default)]
pub struct WidgetLayout {
    sections: [Option<&'static str>; WidgetId::ALL.len()],
}

impl WidgetLayout {
    /// Builds a layout by querying a resolver such as `BarProperties::section`.
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<&'static str>,
    {
        let mut sections = [None; WidgetId::ALL.len()];
        for id in WidgetId::ALL {
            sections[id.index()] = lookup(id.as_str());
        }
        Self { sections }
    }

    pub fn section(&self, id: WidgetId) -> Option<&'static str> {
        self.sections[id.index()]
    }

    pub fn visible(&self, id: WidgetId) -> bool {
        self.section(id).is_some()
    }

    pub fn any_visible(&self, ids: &[WidgetId]) -> bool {
        ids.iter().copied().any(|id| self.visible(id))
    }
}

/// Grouping used by the renderer timers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidgetGroup {
    Clock,
    Volume,
    Conversation,
    Stats,
    Workspaces,
    Package,
}

impl WidgetGroup {
    pub const ALL: [Self; 6] = [
        Self::Clock,
        Self::Volume,
        Self::Conversation,
        Self::Stats,
        Self::Workspaces,
        Self::Package,
    ];
}

/// User-triggered widget action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WidgetAction {
    Launcher,
    ConversationToggle,
    VolumeScroll {
        id: WidgetId,
        up: bool,
    },
    VolumeMute {
        id: WidgetId,
    },
    Alerts,
    Network,
    Bluetooth,
    /// Switch to the workspace with this Hyprland name.
    WorkspaceClick {
        name: String,
    },
    /// Cycle to the next (`up`) or previous workspace.
    WorkspaceScroll {
        up: bool,
    },
    PackageRefresh,
}

/// Owns widget state and produces updates for any renderer.
#[derive(Clone)]
pub struct WidgetController {
    layout: Arc<WidgetLayout>,
    clock_format: Arc<str>,
    converse_child: Arc<Mutex<Option<Child>>>,
}

impl WidgetController {
    pub fn new(layout: WidgetLayout, clock_format: impl Into<String>) -> Self {
        Self {
            layout: Arc::new(layout),
            clock_format: Arc::from(clock_format.into().as_str()),
            converse_child: Arc::new(Mutex::new(None)),
        }
    }

    pub fn layout(&self) -> &WidgetLayout {
        &self.layout
    }

    pub fn clock_interval(&self) -> Duration {
        if self.clock_format.contains("%S") {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(30)
        }
    }

    /// Timer intervals for the widgets enabled in the current layout.
    pub fn timer_specs(&self) -> Vec<(Duration, WidgetGroup)> {
        let mut specs = vec![(Duration::from_millis(250), WidgetGroup::Conversation)];
        if self.layout.visible(WidgetId::Clock) {
            specs.push((self.clock_interval(), WidgetGroup::Clock));
        }
        if self
            .layout
            .any_visible(&[WidgetId::VolumeOut, WidgetId::VolumeIn])
        {
            specs.push((Duration::from_secs(2), WidgetGroup::Volume));
        }
        if self.layout.any_visible(&[
            WidgetId::Network,
            WidgetId::Alerts,
            WidgetId::Bluetooth,
            WidgetId::Cpu,
            WidgetId::Memory,
            WidgetId::Disk,
        ]) {
            specs.push((Duration::from_secs(3), WidgetGroup::Stats));
        }
        if self.layout.visible(WidgetId::Workspaces) {
            specs.push((Duration::from_secs(1), WidgetGroup::Workspaces));
        }
        if self.layout.visible(WidgetId::Package) {
            specs.push((Duration::from_secs(5), WidgetGroup::Package));
        }
        specs
    }

    /// Writes the resolved visibility and section of every widget.
    pub fn apply_layout<S: WidgetSink>(&self, sink: &S) {
        for id in WidgetId::ALL {
            let visible = self.layout.visible(id);
            sink.set_visible(id, visible);
            if visible && let Some(section) = self.layout.section(id) {
                sink.set_section(id, section);
            }
        }
    }

    /// Samples one group of widgets.
    pub fn sample(&self, group: WidgetGroup) -> Option<WidgetUpdate> {
        match group {
            WidgetGroup::Clock => self
                .layout
                .visible(WidgetId::Clock)
                .then(|| WidgetUpdate::text(WidgetId::Clock, format_clock(&self.clock_format))),
            WidgetGroup::Volume => {
                let mut update = WidgetUpdate::default();
                if self.layout.visible(WidgetId::VolumeOut) {
                    let info = read_volume("@DEFAULT_AUDIO_SINK@");
                    update = update
                        .with(WidgetId::VolumeOut, WidgetValue::Text(info.text))
                        .with(WidgetId::VolumeOut, WidgetValue::Muted(info.muted));
                }
                if self.layout.visible(WidgetId::VolumeIn) {
                    let info = read_volume("@DEFAULT_AUDIO_SOURCE@");
                    update = update
                        .with(WidgetId::VolumeIn, WidgetValue::Text(info.text))
                        .with(WidgetId::VolumeIn, WidgetValue::Muted(info.muted));
                }
                (!update.is_empty()).then_some(update)
            }
            WidgetGroup::Conversation => Some(WidgetUpdate::active(
                WidgetId::Conversation,
                conversation_active(&self.converse_child),
            )),
            WidgetGroup::Stats => {
                let mut update = WidgetUpdate::default();
                if self.layout.visible(WidgetId::Network) {
                    update = update.with(WidgetId::Network, WidgetValue::Text(read_network()));
                }
                if self.layout.visible(WidgetId::Alerts) {
                    update = update.with(WidgetId::Alerts, WidgetValue::Text(read_alerts()));
                }
                if self.layout.visible(WidgetId::Bluetooth) {
                    update = update.with(WidgetId::Bluetooth, WidgetValue::Text(read_bluetooth()));
                }
                if self.layout.visible(WidgetId::Cpu) {
                    update = update.with(WidgetId::Cpu, WidgetValue::Text(read_cpu()));
                }
                if self.layout.visible(WidgetId::Memory) {
                    update = update.with(WidgetId::Memory, WidgetValue::Text(read_memory()));
                }
                if self.layout.visible(WidgetId::Disk) {
                    update = update.with(WidgetId::Disk, WidgetValue::Text(read_disk()));
                }
                (!update.is_empty()).then_some(update)
            }
            WidgetGroup::Workspaces => self
                .layout
                .visible(WidgetId::Workspaces)
                .then(|| WidgetUpdate::workspaces(WidgetId::Workspaces, read_workspaces())),
            WidgetGroup::Package => self
                .layout
                .visible(WidgetId::Package)
                .then(|| WidgetUpdate::text(WidgetId::Package, read_package_updates())),
        }
    }

    /// Samples all groups and writes them to `sink`.
    pub fn sample_all<S: WidgetSink>(&self, sink: &S) {
        for group in WidgetGroup::ALL {
            if let Some(update) = self.sample(group) {
                update.apply(sink);
            }
        }
    }

    /// Performs an action and returns the immediate update, if any.
    pub fn act(&self, action: WidgetAction) -> Option<WidgetUpdate> {
        match action {
            WidgetAction::Launcher => {
                let exe = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.to_str().map(|s| s.to_string()))
                    .unwrap_or_else(|| "beca".to_string());
                if let Ok(child) = Command::new(exe).args(["mod", "launcher:show"]).spawn() {
                    spawn_reaping(child);
                }
                None
            }
            WidgetAction::ConversationToggle => {
                let active = converse_spawn_or_signal(&self.converse_child);
                Some(WidgetUpdate::active(WidgetId::Conversation, active))
            }
            WidgetAction::VolumeScroll { id, up } => {
                let target = volume_target(id)?;
                adjust_volume(target, up);
                let info = read_volume(target);
                show_volume_osd(id, &info);
                Some(WidgetUpdate::volume(id, info))
            }
            WidgetAction::VolumeMute { id } => {
                let target = volume_target(id)?;
                toggle_volume_mute(target);
                let info = read_volume(target);
                show_volume_osd(id, &info);
                Some(WidgetUpdate::volume(id, info))
            }
            WidgetAction::Alerts => {
                open_alerts_panel();
                None
            }
            WidgetAction::Network => {
                open_network_panel();
                None
            }
            WidgetAction::Bluetooth => {
                open_bluetooth_panel();
                None
            }
            WidgetAction::WorkspaceClick { name } => {
                switch_workspace(&name);
                // Hyprland can still report the previous workspace for a few
                // milliseconds, so show the requested one right away instead of
                // blinking an empty selection until the next sample.
                let mut info = read_workspaces();
                mark_workspace_active(&mut info, &name);
                Some(WidgetUpdate::workspaces(WidgetId::Workspaces, info))
            }
            WidgetAction::WorkspaceScroll { up } => {
                cycle_workspace(up);
                Some(WidgetUpdate::workspaces(
                    WidgetId::Workspaces,
                    read_workspaces(),
                ))
            }
            WidgetAction::PackageRefresh => {
                refresh_package_updates();
                None
            }
        }
    }
}

impl WidgetUpdate {
    fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

fn volume_target(id: WidgetId) -> Option<&'static str> {
    match id {
        WidgetId::VolumeOut => Some("@DEFAULT_AUDIO_SINK@"),
        WidgetId::VolumeIn => Some("@DEFAULT_AUDIO_SOURCE@"),
        _ => None,
    }
}

fn show_volume_osd(id: WidgetId, info: &VolumeInfo) {
    let kind = match id {
        WidgetId::VolumeOut => "volume",
        WidgetId::VolumeIn => "mic",
        _ => return,
    };
    let value = info
        .text
        .trim_end_matches('%')
        .trim()
        .parse::<f32>()
        .unwrap_or(0.0)
        .clamp(0.0, 150.0) as i32;
    let exe = std::env::current_exe().unwrap_or_else(|_| "beca".into());
    let mut cmd = Command::new(exe);
    cmd.args([
        "mod",
        "osd:show",
        "--kind",
        kind,
        "--value",
        &value.to_string(),
    ]);
    if info.muted {
        cmd.arg("--muted");
    }
    let _ = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(spawn_reaping);
}

fn conversation_active(slot: &Mutex<Option<Child>>) -> bool {
    match slot.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) | Err(_) => true,
                Ok(Some(_)) => {
                    *slot = None;
                    false
                }
            },
            None => false,
        },
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_names_and_aliases() {
        assert_eq!(WidgetId::parse(" clock "), Some(WidgetId::Clock));
        assert_eq!(WidgetId::parse("time"), Some(WidgetId::Clock));
        assert_eq!(WidgetId::parse("apps"), Some(WidgetId::Launcher));
        assert_eq!(WidgetId::parse("mic"), Some(WidgetId::VolumeIn));
        assert_eq!(WidgetId::parse("bt"), Some(WidgetId::Bluetooth));
        assert_eq!(WidgetId::parse("unknown"), None);
    }

    #[test]
    fn canonical_names_round_trip() {
        for name in [
            "launcher",
            "clock",
            "conversation",
            "volume-out",
            "volume-in",
            "network",
            "alerts",
            "bluetooth",
            "cpu",
            "memory",
            "disk",
            "workspaces",
            "package",
        ] {
            let id = WidgetId::parse(name).expect("name should parse");
            assert_eq!(id.as_str(), name);
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        values: std::cell::RefCell<Vec<(WidgetId, WidgetValue)>>,
    }

    impl WidgetSink for RecordingSink {
        fn set_visible(&self, id: WidgetId, visible: bool) {
            self.values
                .borrow_mut()
                .push((id, WidgetValue::Active(visible)));
        }
        fn set_section(&self, id: WidgetId, section: &'static str) {
            self.values
                .borrow_mut()
                .push((id, WidgetValue::Text(section.into())));
        }
        fn set_text(&self, id: WidgetId, text: &str) {
            self.values
                .borrow_mut()
                .push((id, WidgetValue::Text(text.into())));
        }
        fn set_muted(&self, id: WidgetId, muted: bool) {
            self.values
                .borrow_mut()
                .push((id, WidgetValue::Muted(muted)));
        }
        fn set_active(&self, id: WidgetId, active: bool) {
            self.values
                .borrow_mut()
                .push((id, WidgetValue::Active(active)));
        }
    }

    #[test]
    fn layout_uses_the_shared_widget_ids() {
        let layout = WidgetLayout::from_lookup(|name| match name {
            "clock" => Some("center"),
            "volume-out" => Some("end"),
            _ => None,
        });
        let controller = WidgetController::new(layout, "%H:%M");
        let sink = RecordingSink::default();

        controller.apply_layout(&sink);

        assert!(controller.layout().visible(WidgetId::Clock));
        assert!(controller.layout().visible(WidgetId::VolumeOut));
        assert!(!controller.layout().visible(WidgetId::Cpu));
        assert_eq!(controller.layout().section(WidgetId::Clock), Some("center"));
        assert!(!sink.values.borrow().is_empty());
    }

    #[test]
    fn timer_specs_include_only_enabled_groups() {
        let layout = WidgetLayout::from_lookup(|name| match name {
            "clock" => Some("begin"),
            "network" => Some("end"),
            _ => None,
        });
        let controller = WidgetController::new(layout, "%H:%M");
        let specs = controller.timer_specs();

        assert_eq!(specs.len(), 3);
        assert!(specs.iter().any(|(_, g)| *g == WidgetGroup::Conversation));
        assert!(specs.iter().any(|(_, g)| *g == WidgetGroup::Clock));
        assert!(specs.iter().any(|(_, g)| *g == WidgetGroup::Stats));
        assert!(!specs.iter().any(|(_, g)| *g == WidgetGroup::Volume));
    }

    #[test]
    fn hidden_groups_are_not_sampled() {
        let layout = WidgetLayout::from_lookup(|_| None);
        let controller = WidgetController::new(layout, "%H:%M");

        assert!(controller.sample(WidgetGroup::Clock).is_none());
        assert!(controller.sample(WidgetGroup::Volume).is_none());
        assert!(controller.sample(WidgetGroup::Stats).is_none());
        assert!(controller.sample(WidgetGroup::Workspaces).is_none());
        assert!(controller.sample(WidgetGroup::Package).is_none());
        assert_eq!(
            controller.sample(WidgetGroup::Conversation),
            Some(WidgetUpdate::active(WidgetId::Conversation, false))
        );
    }

    #[test]
    fn every_widget_id_has_a_layout_slot() {
        // Regression test for the startup panic when `WidgetId::ALL` grew
        // without resizing `WidgetLayout::sections`.
        for id in WidgetId::ALL {
            assert!(id.index() < WidgetId::ALL.len());
        }
        let layout = WidgetLayout::from_lookup(|name| WidgetId::parse(name).map(|_| "center"));
        let controller = WidgetController::new(layout, "%H:%M");
        let sink = RecordingSink::default();
        controller.apply_layout(&sink);
        assert_eq!(sink.values.borrow().len(), WidgetId::ALL.len() * 2);
    }

    #[test]
    fn workspaces_parse_filter_and_sort() {
        let json = serde_json::json!([
            {"id": 2, "name": "2", "windows": 1},
            {"id": 1, "name": "1", "windows": 1},
            {"id": 5, "name": "5", "windows": 0},
            {"name": "special:scratch", "windows": 1},
        ]);
        let monitors = serde_json::json!([
            {
                "name": "HDMI-A-1",
                "focused": true,
                "activeWorkspace": {"id": 2},
                "specialWorkspace": {"name": ""}
            },
        ]);

        // Hidden scratchpad: the special workspace gets no pill.
        let items = workspaces_from_json(&json, &monitors);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "1");
        assert_eq!(items[1].name, "2");
        assert!(items[1].active);
        assert!(items[1].focused);

        // Visible scratchpad: sorted after the normal workspaces.
        let monitors = serde_json::json!([
            {
                "name": "HDMI-A-1",
                "focused": true,
                "activeWorkspace": {"id": 2},
                "specialWorkspace": {"name": "special:scratch"}
            },
        ]);
        let items = workspaces_from_json(&json, &monitors);
        assert_eq!(items.len(), 3);
        assert_eq!(items[2].name, "special:scratch");
        assert_eq!(items[2].label, "scratch");
        assert!(items[2].special);
        assert!(items[2].active);
        assert!(items[2].focused);
    }

    #[test]
    fn empty_active_workspace_is_kept() {
        let json = serde_json::json!([
            {"id": 3, "name": "3", "windows": 0},
            {"id": 4, "name": "4", "windows": 2},
        ]);
        let monitors = serde_json::json!([
            {"name": "HDMI-A-1", "focused": true, "activeWorkspace": {"id": 3}},
        ]);

        let items = workspaces_from_json(&json, &monitors);

        assert_eq!(items.len(), 2);
        assert!(items[0].active);
        assert!(items[0].focused);
        assert!(items[0].occupied);
    }

    #[test]
    fn workspaces_active_on_other_monitors_are_kept() {
        let json = serde_json::json!([
            {"id": 1, "name": "1", "windows": 0},
            {"id": 6, "name": "6", "windows": 2},
            {"id": 7, "name": "7", "windows": 0},
        ]);
        let monitors = serde_json::json!([
            {"name": "eDP-1", "focused": false, "activeWorkspace": {"id": 1}},
            {"name": "HDMI-A-1", "focused": true, "activeWorkspace": {"id": 6}},
        ]);

        let items = workspaces_from_json(&json, &monitors);

        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["1", "6"]);
        // Empty workspace open on eDP stays visible but is not the focused one.
        assert!(items[0].active);
        assert!(!items[0].focused);
        assert!(items[1].active);
        assert!(items[1].focused);
    }

    #[test]
    fn clicked_workspace_moves_the_focus_marker() {
        let json = serde_json::json!([
            {"id": 1, "name": "1", "windows": 0},
            {"id": 2, "name": "2", "windows": 2},
            {"id": 6, "name": "6", "windows": 1},
            {"id": 7, "name": "7", "windows": 1},
        ]);
        let monitors = serde_json::json!([
            {"name": "eDP-1", "focused": false, "activeWorkspace": {"id": 1}},
            {"name": "HDMI-A-1", "focused": true, "activeWorkspace": {"id": 6}},
        ]);
        let mut info = WorkspacesInfo {
            items: workspaces_from_json(&json, &monitors),
        };

        mark_workspace_active(&mut info, "2");

        let focused: Vec<&str> = info
            .items
            .iter()
            .filter(|item| item.focused)
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(focused, ["2"]);
        // The other monitor keeps its own workspace marked as active.
        let active: Vec<&str> = info
            .items
            .iter()
            .filter(|item| item.active)
            .map(|item| item.name.as_str())
            .collect();
        assert_eq!(active, ["1", "2"]);
        assert!(
            info.items
                .iter()
                .any(|item| item.name == "6" && item.occupied)
        );
    }

    #[test]
    fn run_capture_returns_stdout_on_success() {
        let out = run_capture("sh", &["-c", "printf hello"], Duration::from_secs(2));
        assert_eq!(out, Some((true, "hello".to_string())));
    }

    #[test]
    fn run_capture_kills_helpers_that_overrun_the_timeout() {
        let started = Instant::now();
        let out = run_capture("sh", &["-c", "sleep 5"], Duration::from_millis(150));
        assert!(out.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "timeout should return promptly, took {:?}",
            started.elapsed()
        );
    }
}

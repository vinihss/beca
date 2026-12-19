use serde_json::{Value, json};
use std::collections::HashMap;
use std::process::Command;
use std::time::Duration;

use crate::{
    control,
    state::{is_pid_alive, state},
};

/// Frees the Hyprland reserved area previously used by a bar.
///
/// `hyprctl monitors` reports the *effective* reserved area: the monitor config
/// plus the exclusive zones of mapped layer surfaces. Writing that value back as
/// config would freeze the layer part, and the next bar would reserve it again —
/// each `bar:show-*`/`stop-*` pushes the bars further from the screen edge. The
/// layer part is subtracted so only the config part is preserved.
pub fn clear_reserved(position: &str) {
    let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let monitors: Vec<Value> =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap_or_default();
    let bounds = monitor_vertical_bounds();
    let layer = layer_reserved_heights(&bounds);
    for monitor in monitors {
        let Some(name) = monitor.get("name").and_then(|value| value.as_str()) else {
            continue;
        };
        let reserved = monitor.get("reserved").and_then(|value| value.as_array());
        let left = reserved
            .and_then(|array| array.first())
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let top = reserved
            .and_then(|array| array.get(1))
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let right = reserved
            .and_then(|array| array.get(2))
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let bottom = reserved
            .and_then(|array| array.get(3))
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let (layer_top, layer_bottom) = layer.get(name).copied().unwrap_or((0, 0));
        let config_top = (top - layer_top).max(0);
        let config_bottom = (bottom - layer_bottom).max(0);
        let (new_top, new_bottom) = match position {
            "top" => (0, config_bottom),
            "bottom" => (config_top, 0),
            _ => (config_top, config_bottom),
        };
        if new_top == top && new_bottom == bottom {
            continue;
        }
        let lua = format!(
            "hl.monitor({{output='{name}', reserved={{left={left},top={new_top},right={right},bottom={new_bottom}}}}}); return 'ok'"
        );
        let _ = Command::new("hyprctl").args(["eval", &lua]).status();
    }
}

/// Heights reserved by mapped `beca-bar` layer surfaces, per monitor and side.
///
/// Layer-shell bars reserve their space through the layer surface exclusive
/// zone, so this is the part of `reserved` the monitor config must not adopt.
fn layer_reserved_heights(bounds: &HashMap<String, (i64, i64)>) -> HashMap<String, (i64, i64)> {
    let mut sums: HashMap<String, (i64, i64)> = HashMap::new();
    let Ok(out) = Command::new("hyprctl").args(["layers", "-j"]).output() else {
        return sums;
    };
    if !out.status.success() {
        return sums;
    }
    let Ok(layers) = serde_json::from_slice::<Value>(&out.stdout) else {
        return sums;
    };
    for (monitor_name, monitor) in layers.as_object().into_iter().flatten() {
        let (monitor_y, monitor_height) = bounds
            .get(monitor_name)
            .copied()
            .unwrap_or((0, i64::MAX / 4));
        let Some(levels) = monitor.get("levels").and_then(|value| value.as_object()) else {
            continue;
        };
        let entry = sums.entry(monitor_name.clone()).or_insert((0, 0));
        for layer in levels
            .values()
            .filter_map(|value| value.as_array())
            .flatten()
        {
            if layer.get("namespace").and_then(|value| value.as_str()) != Some("beca-bar") {
                continue;
            }
            let y = layer.get("y").and_then(|value| value.as_i64()).unwrap_or(0);
            let height = layer.get("h").and_then(|value| value.as_i64()).unwrap_or(0);
            if height <= 0 {
                continue;
            }
            // `hyprctl layers` reports global coordinates; monitors can be
            // stacked, so compare against this monitor's own bounds.
            let local_y = y - monitor_y;
            if local_y + height / 2 < monitor_height / 2 {
                entry.0 += height;
            } else {
                entry.1 += height;
            }
        }
    }
    sums
}

/// Vertical bounds of each monitor, keyed by output name.
fn monitor_vertical_bounds() -> HashMap<String, (i64, i64)> {
    let mut bounds = HashMap::new();
    let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return bounds;
    };
    if !out.status.success() {
        return bounds;
    }
    let Ok(monitors) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return bounds;
    };
    for monitor in monitors {
        let Some(name) = monitor.get("name").and_then(|value| value.as_str()) else {
            continue;
        };
        let y = monitor
            .get("y")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let height = monitor
            .get("height")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        bounds.insert(name.to_string(), (y, height));
    }
    bounds
}

/// True when a live `beca-bar` layer surface owned by `pid` is mapped at `position`.
///
/// A supervised process can be alive while its Wayland surface is still waiting for
/// a configure event from the compositor. In that state `bar:status` must not
/// report the bar as usable, otherwise autostart never retries it.
fn layer_surface_visible(pid: u32, position: &str) -> bool {
    let Ok(out) = Command::new("hyprctl").args(["layers", "-j"]).output() else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let Ok(layers) = serde_json::from_slice::<Value>(&out.stdout) else {
        return false;
    };
    let bounds = monitor_vertical_bounds();

    for (monitor_name, monitor) in layers.as_object().into_iter().flatten() {
        let (monitor_y, monitor_height) = bounds
            .get(monitor_name)
            .copied()
            .unwrap_or((0, i64::MAX / 4));
        let Some(levels) = monitor.get("levels").and_then(|value| value.as_object()) else {
            continue;
        };
        for entries in levels.values().filter_map(|value| value.as_array()) {
            for entry in entries {
                if entry.get("namespace").and_then(|value| value.as_str()) != Some("beca-bar") {
                    continue;
                }
                if entry.get("pid").and_then(|value| value.as_u64()) != Some(pid as u64) {
                    continue;
                }
                let y = entry.get("y").and_then(|value| value.as_i64()).unwrap_or(0);
                let height = entry.get("h").and_then(|value| value.as_i64()).unwrap_or(0);
                let at_position = match position {
                    "top" => y <= monitor_y + 2,
                    "bottom" => height > 0 && y + height >= monitor_y + monitor_height - 2,
                    _ => true,
                };
                if at_position {
                    return true;
                }
            }
        }
    }
    false
}

/// Snapshot of running bars.
pub fn status() -> Value {
    let mut st = state().lock().unwrap();
    let mut bars = serde_json::Map::new();
    let keys: Vec<String> = st.bars.keys().cloned().collect();
    for key in keys {
        if let Some(pid) = st.bars.get(&key).copied() {
            if is_pid_alive(pid) {
                let visible = layer_surface_visible(pid, &key);
                bars.insert(
                    key,
                    json!({
                        "running": true,
                        "visible": visible,
                        "pid": pid
                    }),
                );
            } else {
                st.bars.remove(&key);
                st.bar_spawned_at.remove(&key);
                bars.insert(key, json!({"running": false, "visible": false}));
            }
        }
    }
    json!({"ok": true, "bars": bars})
}

/// Resolves the bar position encoded in a module target.
fn position_for_target(target: &str, args: &[String]) -> Option<String> {
    let explicit = match target {
        "bar:show-top" | "bar:hide-top" | "bar:stop-top" => return Some("top".to_string()),
        "bar:show-bottom" | "bar:hide-bottom" | "bar:stop-bottom" => {
            return Some("bottom".to_string());
        }
        "bar:show" | "bar:hide" | "bar:stop" => args.iter().find_map(|arg| {
            if arg == "top" || arg == "bottom" {
                Some(arg.as_str())
            } else {
                None
            }
        }),
        _ => return None,
    };
    let position = explicit
        .or_else(|| args.first().map(String::as_str))
        .unwrap_or("top");
    Some(
        if position == "bottom" {
            "bottom"
        } else {
            "top"
        }
        .to_string(),
    )
}

/// Handles `bar:*` module targets.
pub fn handle(target: &str, args: &[String]) -> Option<Value> {
    if target == "bar:status" {
        let mut response = status();
        response["target"] = json!(target);
        return Some(response);
    }

    let position = position_for_target(target, args);
    if target.contains("hide") || target.contains("stop") {
        let position = position?;
        let mut st = state().lock().unwrap();
        if let Some(pid) = st.bars.remove(&position) {
            st.bar_spawned_at.remove(&position);
            if is_pid_alive(pid) {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
            drop(st);
            clear_reserved(&position);
            return Some(json!({
                "ok": true, "target": target, "position": position, "stopped": true, "pid": pid
            }));
        }
        st.bar_spawned_at.remove(&position);
        drop(st);
        clear_reserved(&position);
        return Some(json!({
            "ok": true, "target": target, "position": position,
            "stopped": false, "note": "not running"
        }));
    }

    if target.contains("show") {
        let position = position?;
        {
            let mut st = state().lock().unwrap();
            if let Some(pid) = st.bars.get(&position).copied() {
                if is_pid_alive(pid) && layer_surface_visible(pid, &position) {
                    return Some(json!({
                        "ok": true, "target": target, "position": position,
                        "mode": "already-running", "pid": pid, "visible": true
                    }));
                }
                // A live process without a mapped surface is stuck waiting for the
                // compositor. Give it a short grace period before replacing it.
                if is_pid_alive(pid)
                    && st
                        .bar_spawned_at
                        .get(&position)
                        .is_some_and(|spawned| spawned.elapsed() < Duration::from_secs(3))
                {
                    return Some(json!({
                        "ok": true, "target": target, "position": position,
                        "mode": "starting", "pid": pid, "visible": false
                    }));
                }
                if is_pid_alive(pid) {
                    let _ = Command::new("kill").arg(pid.to_string()).status();
                }
                st.bars.remove(&position);
                st.bar_spawned_at.remove(&position);
            }
        }
        clear_reserved(&position);

        let spawn_target = if position == "bottom" {
            "bar:show-bottom"
        } else {
            "bar:show-top"
        };
        let mut st = state().lock().unwrap();
        return Some(match control::spawn_local_mod(spawn_target, &[]) {
            Ok(pid) => {
                st.bars.insert(position.clone(), pid);
                st.bar_spawned_at
                    .insert(position.clone(), std::time::Instant::now());
                json!({
                    "ok": true, "target": target, "position": position,
                    "mode": "spawned", "pid": pid, "visible": false
                })
            }
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        });
    }

    None
}

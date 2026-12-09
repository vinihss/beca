pub mod ai;
pub mod bar;
pub mod launcher;
pub mod notify;
pub mod system;
pub mod voice;

use serde_json::{Value, json};

use crate::{control, protocol::Request};

fn osd_mod(target: &str, args: &[String]) -> Option<Value> {
    let action = target.strip_prefix("osd:")?;
    match action {
        "show" => {
            let mut kind = "custom".to_string();
            let mut icon = String::new();
            let mut label = None;
            let mut value = None;
            let mut muted = false;
            let mut duration_ms = 0u32;
            let mut it = args.iter();
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--kind" => {
                        if let Some(v) = it.next() {
                            kind = v.clone();
                        }
                    }
                    "--icon" => {
                        if let Some(v) = it.next() {
                            icon = v.clone();
                        }
                    }
                    "--label" => {
                        if let Some(v) = it.next() {
                            label = Some(v.clone());
                        }
                    }
                    "--value" => {
                        if let Some(v) = it.next() {
                            value = v.parse::<f32>().ok();
                        }
                    }
                    "--muted" => {
                        muted = true;
                    }
                    "--duration-ms" => {
                        if let Some(v) = it.next() {
                            duration_ms = v.parse().unwrap_or(0);
                        }
                    }
                    _ => {}
                }
            }
            let payload = beca_core::OsdPayload {
                kind,
                icon,
                label,
                value,
                muted,
                duration_ms,
            };
            Some(
                notify::handle_ipc(&Request::OsdShow { payload })
                    .unwrap_or_else(|| json!({"ok":false,"error":"osd failed"})),
            )
        }
        _ => None,
    }
}

/// Dispatches a typed request to its handler.
pub fn handle_request(req: Request) -> Value {
    if let Some(v) = notify::handle_ipc(&req) {
        return v;
    }
    match req {
        Request::Ping => system::ping(),
        Request::Version => system::version(),
        Request::HyprlandDispatch { command } => system::hyprland_dispatch_request(&command),
        Request::HyprlandSocketPaths => system::hyprland_socket_paths(),
        Request::HyprlandSubscribe => json!({"ok": true, "type": "subscribed"}),
        Request::Mod { target, args } => handle_mod_request(&target, &args),
        Request::BarStatus => bar::status(),
        Request::LauncherStatus => launcher::status(),
        Request::ConfigReload => system::config_reload(),
        _ => json!({"ok": false, "error": "unhandled request"}),
    }
}

/// Routes a module request to a resident module or spawns it locally.
pub fn handle_mod_request(target: &str, args: &[String]) -> Value {
    if target == "voice:transcribe" {
        return voice::transcribe(args);
    }
    if let Some(response) = ai::handle(target, args) {
        return response;
    }
    if let Some(response) = voice::handle(target, args) {
        return response;
    }
    if let Some(response) = launcher::handle(target, args) {
        return response;
    }
    if let Some(response) = notify::handle(target, args) {
        return response;
    }
    if let Some(response) = osd_mod(target, args) {
        return response;
    }
    if let Some(response) = bar::handle(target, args) {
        return response;
    }

    match control::spawn_local_mod(target, args) {
        Ok(pid) => json!({"ok": true, "target": target, "mode": "spawned", "pid": pid}),
        Err(error) => json!({"ok": false, "error": error, "target": target}),
    }
}

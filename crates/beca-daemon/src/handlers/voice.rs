use serde_json::{Value, json};

use crate::{
    control,
    state::{is_pid_alive, state},
};

pub fn status() -> Value {
    json!({"ok": true, "voice": control::voice_status_inner()})
}

fn wake_status_json(target: &str, enabled: bool, running: bool, pid: Option<u32>) -> Value {
    let cfg = beca_core::config::load().config.modules.voice.wake;
    let mut response = json!({
        "ok": true,
        "target": target,
        "wake": {
            "enabled": enabled,
            "running": running,
            "phrase": cfg.phrase,
            "aliases": cfg.aliases,
            "followup_timeout_ms": cfg.followup_timeout_ms,
            "persisted": true
        }
    });
    if let Some(pid) = pid {
        response["mode"] = json!("resident");
        response["pid"] = json!(pid);
    }
    response
}

/// Runtime wake-word controls: `voice:wake on|off|toggle|status`.
fn wake(target: &str, args: &[String]) -> Value {
    let arg = args
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("status");
    match arg {
        "on" | "off" | "toggle" => match control::ensure_resident_voice() {
            Ok(pid) => match control::send_voice_control_read(&format!("wake {arg}")) {
                Ok(resp) if resp.starts_with("ok") => {
                    let enabled = resp.contains("wake=on");
                    wake_status_json(target, enabled, true, Some(pid))
                }
                Ok(resp) => json!({"ok": false, "error": resp, "target": target}),
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            },
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        },
        "status" => {
            if control::voice_ctl_alive()
                && let Ok(resp) = control::send_voice_control_read("wake status")
                && resp.starts_with("ok")
            {
                let enabled = resp.contains("wake=on");
                let pid = state().lock().unwrap().voice_pid;
                return wake_status_json(target, enabled, true, pid);
            }
            let cfg = beca_core::config::load().config.modules.voice.wake;
            wake_status_json(target, cfg.enabled, false, None)
        }
        other => json!({
            "ok": false,
            "target": target,
            "error": format!("unknown wake action: {other} (expected: on, off, toggle, status)")
        }),
    }
}

/// Transcribes a file in-process instead of through a resident voice server.
pub fn transcribe(args: &[String]) -> Value {
    let target = "voice:transcribe";
    match beca_voice::dispatch("transcribe", args) {
        Ok(_) => json!({"ok": true, "target": target, "mode": "in-process"}),
        Err(error) => json!({"ok": false, "error": error.to_string(), "target": target}),
    }
}

/// Handles `voice:*` module targets.
pub fn handle(target: &str, args: &[String]) -> Option<Value> {
    let action = target.strip_prefix("voice:")?;
    match action {
        "status" => {
            let mut response = status();
            response["target"] = json!(target);
            Some(response)
        }
        "show" | "assistant" | "show-assistant" => {
            if beca_core::config::load().config.modules.voice.respond
                && let Err(error) = control::ensure_resident_ai()
            {
                return Some(json!({"ok": false, "error": error, "target": target}));
            }
            let cmd = if action.starts_with("assistant") {
                "show-assistant"
            } else {
                "show"
            };
            Some(match control::ensure_resident_voice() {
                Ok(pid) => match control::send_voice_control(cmd) {
                    Ok(_) => json!({"ok": true, "target": target, "mode": "resident", "pid": pid}),
                    Err(error) => json!({"ok": false, "error": error, "target": target}),
                },
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            })
        }
        "quick" | "converse" => {
            // Voz usa o residente `beca-ai` para IA; garante que ele suba antes
            // de encaminhar ao processo local de voz.
            if beca_core::config::load().config.modules.voice.respond
                && let Err(error) = control::ensure_resident_ai()
            {
                return Some(json!({"ok": false, "error": error, "target": target}));
            }
            None
        }
        "hide" => Some(match control::send_voice_control("hide") {
            Ok(_) => json!({"ok": true, "target": target}),
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        }),
        "stop" | "quit" => {
            let result = control::send_voice_control("quit");
            state().lock().unwrap().voice_pid = None;
            Some(match result {
                Ok(_) => json!({"ok": true, "target": target, "stopped": true}),
                Err(error) => json!({
                    "ok": true, "target": target, "stopped": false, "note": error
                }),
            })
        }
        "wake" => Some(wake(target, args)),
        "serve" => {
            {
                let mut st = state().lock().unwrap();
                if let Some(pid) = st.voice_pid {
                    if is_pid_alive(pid) {
                        return Some(json!({
                            "ok": true, "target": target,
                            "mode": "already-running", "pid": pid
                        }));
                    }
                    st.voice_pid = None;
                }
            }
            Some(match control::spawn_local_mod("voice:serve", &[]) {
                Ok(pid) => {
                    state().lock().unwrap().voice_pid = Some(pid);
                    json!({"ok": true, "target": target, "mode": "spawned", "pid": pid})
                }
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            })
        }
        _ => None,
    }
}

use serde_json::{Value, json};

use crate::{
    control,
    state::{is_pid_alive, state},
};

pub fn status() -> Value {
    json!({"ok": true, "ai": control::ai_status_inner()})
}

pub fn handle(target: &str, _args: &[String]) -> Option<Value> {
    let action = target.strip_prefix("ai:")?;
    match action {
        "status" => {
            let mut response = status();
            response["target"] = json!(target);
            Some(response)
        }
        "show" | "toggle" => Some(match control::ensure_resident_ai() {
            Ok(pid) => match control::send_ai_control(action) {
                Ok(_) => json!({"ok": true, "target": target, "mode": "resident", "pid": pid}),
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            },
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        }),
        "hide" | "new-session" | "cancel" => Some(match control::send_ai_control(action) {
            Ok(_) => json!({"ok": true, "target": target}),
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        }),
        "stop" | "quit" => {
            let result = control::send_ai_control("quit");
            state().lock().unwrap().ai_pid = None;
            Some(match result {
                Ok(_) => json!({"ok": true, "target": target, "stopped": true}),
                Err(error) => json!({
                    "ok": true, "target": target, "stopped": false, "note": error
                }),
            })
        }
        "serve" => {
            {
                let mut st = state().lock().unwrap();
                if let Some(pid) = st.ai_pid {
                    if is_pid_alive(pid) {
                        return Some(json!({
                            "ok": true, "target": target,
                            "mode": "already-running", "pid": pid
                        }));
                    }
                    st.ai_pid = None;
                }
            }
            Some(match control::spawn_local_mod("ai:serve", &[]) {
                Ok(pid) => {
                    state().lock().unwrap().ai_pid = Some(pid);
                    json!({"ok": true, "target": target, "mode": "spawned", "pid": pid})
                }
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            })
        }
        _ => None,
    }
}

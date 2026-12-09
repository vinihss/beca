use serde_json::{Value, json};

use crate::{
    control,
    protocol::Request,
    state::{is_pid_alive, state},
};

fn forward(payload: &Value) -> Value {
    match control::ensure_resident_notify() {
        Ok(pid) => match control::send_notify_json(payload) {
            Ok(mut resp) => {
                if resp.get("ok").and_then(|v| v.as_bool()).is_none() {
                    resp["ok"] = json!(true);
                }
                resp["mode"] = json!("resident");
                resp["pid"] = json!(pid);
                resp
            }
            Err(error) => json!({"ok": false, "error": error}),
        },
        Err(error) => json!({"ok": false, "error": error}),
    }
}

pub fn status() -> Value {
    json!({"ok": true, "notify": control::notify_status_inner()})
}

pub fn handle(target: &str, args: &[String]) -> Option<Value> {
    let action = target.strip_prefix("notify:")?;
    match action {
        "status" => {
            let mut r = status();
            r["target"] = json!(target);
            Some(r)
        }
        "serve" => {
            {
                let mut st = state().lock().unwrap();
                if let Some(pid) = st.notify_pid {
                    if is_pid_alive(pid) {
                        return Some(
                            json!({"ok": true, "target": target, "mode":"already-running", "pid": pid}),
                        );
                    }
                    st.notify_pid = None;
                }
            }
            Some(match control::spawn_local_mod("notify:serve", &[]) {
                Ok(pid) => {
                    state().lock().unwrap().notify_pid = Some(pid);
                    json!({"ok": true, "target": target, "mode":"spawned", "pid": pid})
                }
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            })
        }
        "hide" | "clear" => Some(match control::ensure_resident_notify() {
            Ok(_) => match control::send_notify_control(action) {
                Ok(_) => json!({"ok": true, "target": target}),
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            },
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        }),
        "dnd" => {
            let mode = args.first().map(String::as_str).unwrap_or("toggle");
            Some(match control::ensure_resident_notify() {
                Ok(_) => match control::send_notify_json(&json!({"type":"dnd","mode":mode})) {
                    Ok(mut resp) => {
                        resp["target"] = json!(target);
                        resp
                    }
                    Err(error) => json!({"ok": false, "error": error, "target": target}),
                },
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            })
        }
        "history" => Some(match control::ensure_resident_notify() {
            Ok(_) => match control::send_notify_json(&json!({"type":"history"})) {
                Ok(mut resp) => {
                    resp["target"] = json!(target);
                    resp
                }
                Err(error) => json!({"ok": false, "error": error, "target": target}),
            },
            Err(error) => json!({"ok": false, "error": error, "target": target}),
        }),
        "stop" | "quit" => {
            let result = control::send_notify_control("quit");
            state().lock().unwrap().notify_pid = None;
            Some(match result {
                Ok(_) => json!({"ok": true, "target": target, "stopped": true}),
                Err(error) => {
                    json!({"ok": true, "target": target, "stopped": false, "note": error})
                }
            })
        }
        _ => None,
    }
}

pub fn handle_ipc(req: &Request) -> Option<Value> {
    match req {
        Request::OsdShow { payload } => Some(forward(&json!({"type":"osd", "payload": payload}))),
        Request::NotifyDnd { mode } => Some(forward(&json!({"type":"dnd", "mode": mode}))),
        Request::NotifyClear => Some(forward(&json!({"type":"clear"}))),
        Request::NotifyDismiss { id } => Some(forward(&json!({"type":"dismiss", "id": id}))),
        Request::NotifyInvokeAction { id, action_id } => Some(forward(
            &json!({"type":"invoke", "id": id, "action_id": action_id}),
        )),
        Request::NotifyPush { item } => Some(forward(&json!({"type":"show", "item": item}))),
        Request::NotifyHistory => Some(forward(&json!({"type":"history"}))),
        _ => None,
    }
}

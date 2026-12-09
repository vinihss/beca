use anyhow::{Result, bail};

use super::{alert, bar, registry};
use crate::cli::parse_target;
use crate::output;

/// Handles `beca mod <target> [args...]`.
pub fn execute(target: &str, local: bool, args: &[String]) -> Result<()> {
    if target == "list" {
        for (name, description) in registry::list_modules() {
            println!("{name}\t{description}");
        }
        return Ok(());
    }

    let (module, action) = parse_target(target)?;
    if action == "info" {
        if let Some(info) = registry::module_info(&module) {
            println!("{info}");
            return Ok(());
        }
        bail!("unknown module: {module} (available: ai, alert, bar, launcher, notify, osd, voice)");
    }

    let no_daemon = local || std::env::var_os("BECA_NO_DAEMON").is_some();
    if !no_daemon
        && module != "alert"
        && target != "voice:transcribe"
        && let Some(response) = beca_daemon::try_route_mod(target, args)
    {
        output::ok_or_error(&response, "daemon routing failed")?;
        return output::print_json(&response);
    }

    dispatch(&module, &action, args)
}

/// Dispatches a module action locally, bypassing the daemon.
fn dispatch(module: &str, action: &str, args: &[String]) -> Result<()> {
    match module {
        "ai" => beca_ai::dispatch(action, args),
        "alert" => alert::dispatch(action, args),
        "notify" => beca_notify::dispatch(action, args),
        "osd" => match action {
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
                // Prefer daemon (warms resident) but fall back to direct resident ctl.
                let req = serde_json::json!({"type":"osd.show", "payload": payload});
                let resp = match beca_daemon::client::send_request(&req) {
                    Ok(r) => r,
                    Err(_) => beca_notify::send_control_json(
                        &serde_json::json!({"type":"osd","payload": payload}),
                    )?,
                };
                crate::output::ok_or_error(&resp, "osd show failed")?;
                crate::output::print_json(&resp)
            }
            other => anyhow::bail!("unknown osd action: {other} (expected: show)"),
        },
        "launcher" | "apps" => match action {
            "show" => beca_launcher::show(),
            "serve" => beca_launcher::serve(),
            "hide" => beca_launcher::send_control("hide"),
            "stop" | "quit" => beca_launcher::send_control("quit"),
            other => {
                bail!("unknown launcher action: {other} (expected: show, serve, hide, stop)")
            }
        },
        "bar" => bar::dispatch(action, args),
        "voice" => beca_voice::dispatch(action, args),
        other => bail!(
            "unknown module: {other} (available: ai, alert, bar, launcher, notify, osd, voice)"
        ),
    }
}

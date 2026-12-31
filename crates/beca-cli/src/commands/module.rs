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
        "shortcuts" => match action {
            "show" => {
                // Procura o plugin em diretórios externos registrados (ex: ~/beca-plugins/shortcuts/main.lua)
                let script = find_plugin_script("shortcuts")?;
                beca_core::lua::runner::run_script_with(&script, args, beca_voice::install_lua)
            }
            "info" => {
                println!("module: shortcuts (external plugin)");
                Ok(())
            }
            other => bail!("unknown shortcuts action: {other} (expected: show, info)"),
        },
        other => bail!(
            "unknown module: {other} (available: ai, alert, bar, launcher, notify, osd, shortcuts, voice)"
        ),
    }
}

/// Procura o script de um plugin externo em diretórios conhecidos.
/// Retorna o caminho para `<nome>/main.lua` se encontrado.
fn find_plugin_script(name: &str) -> anyhow::Result<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let xdg_data = std::env::var("XDG_DATA_HOME").unwrap_or_default();

    let candidates: Vec<std::path::PathBuf> = vec![
        // Diretório externo padrão do usuário
        std::path::Path::new(&home)
            .join("beca-plugins")
            .join(name)
            .join("main.lua"),
        // Diretório XDG data
        if !xdg_data.is_empty() {
            std::path::Path::new(&xdg_data)
                .join("beca")
                .join("plugins")
                .join(name)
                .join("main.lua")
        } else {
            std::path::PathBuf::new()
        },
        // Fallback padrão
        std::path::Path::new(&home)
            .join(".local/share/beca/plugins")
            .join(name)
            .join("main.lua"),
    ];

    for path in &candidates {
        if path.is_file() && !path.to_string_lossy().is_empty() {
            return Ok(path.to_string_lossy().to_string());
        }
    }

    anyhow::bail!(
        "plugin script '{name}' not found. Checked: {}",
        candidates
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
}

pub mod model;
pub mod server;
pub mod state;

use anyhow::{Context, Result};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

pub fn control_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("beca").join("notify.ctl")
    } else {
        beca_core::config::BecaPaths::resolve()
            .config_dir
            .join("notify.ctl")
    }
}

pub fn send_control(command: &str) -> Result<()> {
    use std::io::{BufRead, BufReader};
    let path = control_socket_path();
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("notify control socket unavailable: {}", path.display()))?;
    writeln!(stream, "{command}")?;
    stream.flush()?;
    // Best-effort read ack (server may exit on quit).
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    Ok(())
}

pub fn send_control_json(value: &serde_json::Value) -> Result<serde_json::Value> {
    use std::io::{BufRead, BufReader};
    let path = control_socket_path();
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("notify control socket unavailable: {}", path.display()))?;
    serde_json::to_writer(&mut stream, value)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let resp =
        serde_json::from_str(line.trim()).unwrap_or_else(|_| serde_json::json!({"ok": true}));
    Ok(resp)
}

pub fn dispatch(action: &str, args: &[String]) -> Result<()> {
    match action {
        "serve" => server::serve(),
        "hide" => send_control("hide"),
        "stop" | "quit" => send_control("quit"),
        "status" => {
            let resp = send_control_json(&serde_json::json!({"type":"status"}))?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            Ok(())
        }
        "dnd" => {
            let mode = args.first().map(String::as_str).unwrap_or("toggle");
            let resp = send_control_json(&serde_json::json!({"type":"dnd","mode":mode}))?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            Ok(())
        }
        "clear" => {
            let resp = send_control_json(&serde_json::json!({"type":"clear"}))?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            Ok(())
        }
        "history" => {
            let resp = send_control_json(&serde_json::json!({"type":"history"}))?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            Ok(())
        }
        other => anyhow::bail!("unknown notify action: {other}"),
    }
}

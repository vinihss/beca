pub mod agent;
pub mod gateway;
pub mod runner;
pub mod server;
pub mod session;

use std::io::Write;

use anyhow::{Context, Result};

pub use server::control_socket_path;

pub fn show() -> Result<()> {
    // Se já há um residente `ai:serve` exporindo `ai.ctl`, apenas mostra a UI
    // existente em vez de iniciar um segundo processo com estado separado.
    if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(server::control_socket_path()) {
        use std::io::Write;
        writeln!(stream, "show")?;
        stream.flush()?;
        return Ok(());
    }
    // Caso contrário, inicia um novo residente (que expõe `ai.ctl` e compartilha
    // estado com a voz).
    runner::run(true)
}

pub fn serve() -> Result<()> {
    runner::run(true)
}

pub fn send_control(command: &str) -> Result<()> {
    let path = control_socket_path();
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .with_context(|| format!("AI control socket unavailable: {}", path.display()))?;
    writeln!(stream, "{command}")?;
    stream.flush()?;
    Ok(())
}

pub fn dispatch(action: &str, _args: &[String]) -> Result<()> {
    match action {
        "show" => show(),
        "serve" => serve(),
        "hide" => send_control("hide"),
        "toggle" => send_control("toggle"),
        "new-session" => send_control("new-session"),
        "cancel" => send_control("cancel"),
        "status" => send_control("status"),
        "stop" | "quit" => send_control("quit"),
        other => anyhow::bail!(
            "unknown ai action: {other} (expected: show, serve, hide, toggle, new-session, cancel, status, stop)"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_socket_uses_beca_runtime_dir() {
        let path = control_socket_path();
        assert!(path.ends_with("ai.ctl"));
    }
}

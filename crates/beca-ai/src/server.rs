use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use anyhow::{Context, Result};
use slint::ComponentHandle;

use beca_ui::{AiHistoryWindow, AiPromptWindow};

#[derive(Debug, Clone, Copy)]
pub enum ControlEvent {
    NewSession,
    Cancel,
}

pub struct AiServer {
    path: PathBuf,
    handle: Option<thread::JoinHandle<()>>,
}

impl AiServer {
    pub fn close(mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub fn control_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("beca").join("ai.ctl")
    } else {
        beca_core::config::BecaPaths::resolve()
            .config_dir
            .join("ai.ctl")
    }
}

pub fn serve(
    quit: Arc<AtomicBool>,
    prompt: &AiPromptWindow,
    history: &AiHistoryWindow,
    visible: Arc<AtomicBool>,
    control_tx: mpsc::Sender<ControlEvent>,
) -> Result<AiServer> {
    let path = control_socket_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create runtime dir {}", parent.display()))?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("bind AI control socket {}", path.display()))?;
    listener
        .set_nonblocking(true)
        .with_context(|| format!("set nonblocking on {}", path.display()))?;

    let prompt = prompt.as_weak();
    let history = history.as_weak();
    let handle = thread::spawn(move || {
        while !quit.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    handle_client(stream, &prompt, &history, &quit, &visible, &control_tx);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });

    Ok(AiServer {
        path,
        handle: Some(handle),
    })
}

fn handle_client(
    stream: UnixStream,
    prompt: &slint::Weak<AiPromptWindow>,
    history: &slint::Weak<AiHistoryWindow>,
    quit: &Arc<AtomicBool>,
    visible: &Arc<AtomicBool>,
    control_tx: &mpsc::Sender<ControlEvent>,
) {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let command = line.trim();
    match command {
        "show" => set_visible(prompt, history, visible, true),
        "hide" => set_visible(prompt, history, visible, false),
        "toggle" => {
            let next = !visible.load(Ordering::Relaxed);
            set_visible(prompt, history, visible, next);
        }
        "new-session" => {
            let _ = control_tx.send(ControlEvent::NewSession);
        }
        "cancel" => {
            let _ = control_tx.send(ControlEvent::Cancel);
        }
        "quit" => quit.store(true, Ordering::Relaxed),
        "status" => {
            let _ = reader.get_mut().write_all(b"ok\n");
        }
        _ => {
            let _ = reader
                .get_mut()
                .write_all(format!("unknown command: {command}\n").as_bytes());
        }
    }
}

fn set_visible(
    prompt: &slint::Weak<AiPromptWindow>,
    history: &slint::Weak<AiHistoryWindow>,
    visible_flag: &Arc<AtomicBool>,
    visible: bool,
) {
    let prompt = prompt.clone();
    let history = history.clone();
    visible_flag.store(visible, Ordering::Relaxed);
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(prompt) = prompt.upgrade() {
            let _ = if visible {
                prompt.show()
            } else {
                prompt.hide()
            };
        }
        if let Some(history) = history.upgrade() {
            let _ = if visible {
                history.show()
            } else {
                history.hide()
            };
        }
    });
}

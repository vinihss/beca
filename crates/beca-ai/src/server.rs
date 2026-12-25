use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use beca_ui::{AiHistoryWindow, AiPromptWindow};

/// Limite do transcript enviado por uma sessão de voz (8 KiB).
pub const MAX_VOICE_TRANSCRIPT_BYTES: usize = 8 * 1024;

/// Eventos emitidos no socket `ai.ctl` para uma submissão `submit-voice`.
/// Uma linha JSON por evento, até `done` (ou fechamento da conexão).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum VoiceEvent {
    Delta {
        run_id: u64,
        text: String,
    },
    Confirm {
        run_id: u64,
        text: String,
    },
    Question {
        run_id: u64,
        text: String,
    },
    Done {
        run_id: u64,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

#[derive(Debug)]
pub enum ControlEvent {
    NewSession,
    Cancel,
    SubmitVoice {
        transcript: String,
        events: mpsc::Sender<VoiceEvent>,
    },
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

/// Valida o comando `submit-voice <json>` e devolve o transcript verbatim.
pub fn parse_submit_voice(command: &str) -> std::result::Result<String, String> {
    let Some(payload) = command.strip_prefix("submit-voice ") else {
        return Err("invalid submit-voice command".to_string());
    };
    if payload.len() > MAX_VOICE_TRANSCRIPT_BYTES {
        return Err("transcript too large".to_string());
    }
    let value: serde_json::Value =
        serde_json::from_str(payload).map_err(|_| "invalid submit-voice json".to_string())?;
    let transcript = value
        .get("transcript")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing transcript".to_string())?
        .trim();
    if transcript.is_empty() {
        return Err("empty transcript".to_string());
    }
    if transcript.len() > MAX_VOICE_TRANSCRIPT_BYTES {
        return Err("transcript too large".to_string());
    }
    Ok(transcript.to_string())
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
                    let prompt = prompt.clone();
                    let history = history.clone();
                    let quit = quit.clone();
                    let visible = visible.clone();
                    let control_tx = control_tx.clone();
                    thread::spawn(move || {
                        handle_client(stream, &prompt, &history, &quit, &visible, &control_tx);
                    });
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

fn read_command_line(stream: &mut UnixStream) -> Option<String> {
    let mut bytes = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                bytes.push(byte[0]);
                if byte[0] == b'\n' || bytes.len() > MAX_VOICE_TRANSCRIPT_BYTES + 512 {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    String::from_utf8(bytes).ok()
}

fn handle_client(
    mut stream: UnixStream,
    prompt: &slint::Weak<AiPromptWindow>,
    history: &slint::Weak<AiHistoryWindow>,
    quit: &Arc<AtomicBool>,
    visible: &Arc<AtomicBool>,
    control_tx: &mpsc::Sender<ControlEvent>,
) {
    let Some(line) = read_command_line(&mut stream) else {
        return;
    };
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
            let _ = stream.write_all(b"ok\n");
        }
        _ if command == "submit-voice" || command.starts_with("submit-voice ") => {
            handle_submit_voice(command, stream, quit, control_tx);
        }
        _ => {
            let _ = stream.write_all(format!("unknown command: {command}\n").as_bytes());
        }
    }
}

fn handle_submit_voice(
    command: &str,
    mut stream: UnixStream,
    quit: &Arc<AtomicBool>,
    control_tx: &mpsc::Sender<ControlEvent>,
) {
    let transcript = match parse_submit_voice(command) {
        Ok(transcript) => transcript,
        Err(reason) => {
            let _ = stream.write_all(format!("err {reason}\n").as_bytes());
            return;
        }
    };
    let (event_tx, event_rx) = mpsc::channel::<VoiceEvent>();
    if control_tx
        .send(ControlEvent::SubmitVoice {
            transcript,
            events: event_tx,
        })
        .is_err()
    {
        let _ = stream.write_all(b"err ai resident unavailable\n");
        return;
    }
    let _ = stream.write_all(b"ok\n");
    let _ = stream.flush();
    if stream.set_nonblocking(true).is_err() {
        let _ = control_tx.send(ControlEvent::Cancel);
        return;
    }

    let mut cancel_text = String::new();
    let mut input = [0u8; 128];
    loop {
        match stream.read(&mut input) {
            Ok(0) => {
                let _ = control_tx.send(ControlEvent::Cancel);
                break;
            }
            Ok(n) => {
                cancel_text.push_str(&String::from_utf8_lossy(&input[..n]));
                if cancel_text.contains("cancel") {
                    let _ = control_tx.send(ControlEvent::Cancel);
                    let _ = stream.write_all(
                        b"{\"event\":\"done\",\"run_id\":0,\"content\":\"\",\"error\":\"cancelled\"}\n",
                    );
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => {
                let _ = control_tx.send(ControlEvent::Cancel);
                break;
            }
        }
        match event_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => {
                let done = matches!(event, VoiceEvent::Done { .. });
                let Ok(payload) = serde_json::to_string(&event) else {
                    continue;
                };
                if stream.write_all(format!("{payload}\n").as_bytes()).is_err()
                    || stream.flush().is_err()
                {
                    let _ = control_tx.send(ControlEvent::Cancel);
                    break;
                }
                if done {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if quit.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_submit_voice_transcript() {
        let command = r#"submit-voice {"transcript":"Qual é a capital do Brasil? É Brasília!"}"#;
        assert_eq!(
            parse_submit_voice(command).unwrap(),
            "Qual é a capital do Brasil? É Brasília!"
        );
    }

    #[test]
    fn rejects_invalid_or_oversized_submit_voice() {
        assert!(parse_submit_voice("status").is_err());
        assert!(parse_submit_voice("submit-voice {}").is_err());
        assert!(parse_submit_voice(r#"submit-voice {"transcript":"   "}"#).is_err());
        assert!(parse_submit_voice("submit-voice not-json").is_err());
        let huge = format!(r#"submit-voice {{"transcript":"{}"}}"#, "a".repeat(9000));
        assert_eq!(
            parse_submit_voice(&huge).unwrap_err(),
            "transcript too large"
        );
    }

    #[test]
    fn voice_event_wire_format_is_stable() {
        let event = VoiceEvent::Done {
            run_id: 7,
            content: "Brasília.".into(),
            error: None,
        };
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"event":"done","run_id":7,"content":"Brasília."}"#
        );
        let delta = VoiceEvent::Delta {
            run_id: 7,
            text: "Bras".into(),
        };
        assert_eq!(
            serde_json::to_string(&delta).unwrap(),
            r#"{"event":"delta","run_id":7,"text":"Bras"}"#
        );
    }
}

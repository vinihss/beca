//! Cliente de voz para o residente `beca-ai` (`ai.ctl submit-voice`).
//!
//! A voz não chama LLM diretamente: envia o transcript ao residente, recebe
//! deltas em linhas JSON e sintetiza TTS em streaming a partir desses deltas.
//! O histórico da conversa é um espelho efêmero do gateway (não grava
//! `session.json` local); o `session_id` da conversa fica em `gateway_session.json`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value as JsonValue;

use super::streaming::{TtsOptions, speak_stream, take_chunk};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const READ_STEP: Duration = Duration::from_millis(100);
const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiVoiceEvent {
    Delta(String),
    Confirm {
        text: String,
    },
    Question {
        text: String,
    },
    Done {
        content: String,
        error: Option<String>,
    },
}

/// Caminho do socket de controle do residente `beca-ai`, idêntico ao de
/// `crates/beca-ai/src/server.rs`.
pub fn control_socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("beca").join("ai.ctl")
    } else {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .unwrap_or_else(|| PathBuf::from(".config"));
        base.join("beca").join("ai.ctl")
    }
}

/// Faz o parse de uma linha JSON emitida por `ai.ctl submit-voice`.
/// Retorna `None` para ack (`ok`), linhas vazias ou eventos desconhecidos.
pub fn parse_event(line: &str) -> Option<AiVoiceEvent> {
    let value: JsonValue = serde_json::from_str(line.trim()).ok()?;
    match value.get("event")?.as_str()? {
        "delta" => Some(AiVoiceEvent::Delta(
            value.get("text")?.as_str()?.to_string(),
        )),
        "confirm" => Some(AiVoiceEvent::Confirm {
            text: value.get("text")?.as_str()?.to_string(),
        }),
        "question" => Some(AiVoiceEvent::Question {
            text: value.get("text")?.as_str()?.to_string(),
        }),
        "done" => Some(AiVoiceEvent::Done {
            content: value
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            error: value
                .get("error")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }),
        _ => None,
    }
}

fn connect(path: &std::path::Path) -> Result<UnixStream, String> {
    let started = Instant::now();
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(error) => {
                if started.elapsed() >= CONNECT_TIMEOUT {
                    return Err(format!(
                        "ai.ctl unavailable at {}: {error} (start ai:serve)",
                        path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Submete um transcript de voz ao residente `beca-ai` e devolve o texto final.
/// `on_event` recebe cada evento conforme chega (para atualizar a UI).
pub fn submit_voice(
    transcript: &str,
    cancel: &Arc<AtomicBool>,
    on_event: &dyn Fn(AiVoiceEvent),
) -> Result<String, String> {
    submit_voice_to(&control_socket_path(), transcript, cancel, on_event)
}

fn submit_voice_to(
    path: &std::path::Path,
    transcript: &str,
    cancel: &Arc<AtomicBool>,
    on_event: &dyn Fn(AiVoiceEvent),
) -> Result<String, String> {
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return Err("empty transcript".to_string());
    }
    if transcript.len() > 8 * 1024 {
        return Err("transcript too large".to_string());
    }
    let stream = connect(path)?;
    stream
        .set_read_timeout(Some(READ_STEP))
        .map_err(|e| format!("ai.ctl read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| format!("ai.ctl write timeout: {e}"))?;
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("ai.ctl clone failed: {e}"))?;
    let payload = serde_json::json!({ "transcript": transcript }).to_string();
    if let Err(error) = writeln!(writer, "submit-voice {payload}").and_then(|_| writer.flush()) {
        return Err(format!("ai.ctl write failed: {error}"));
    }
    let mut reader = BufReader::new(stream);
    let mut ack = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = writer.write_all(b"cancel\n");
            return Err("cancelled".to_string());
        }
        match reader.read_line(&mut ack) {
            Ok(0) => return Err("ai.ctl closed before ack".to_string()),
            Ok(_) => break,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(format!("ai.ctl ack failed: {error}")),
        }
    }
    match ack.trim() {
        "ok" => {}
        other if other.starts_with("err ") => return Err(other[4..].to_string()),
        other => return Err(format!("unexpected ai.ctl ack: {other}")),
    }

    let mut answer = String::new();
    let mut blocked: Option<String> = None;
    let mut expected_run: Option<u64> = None;
    let mut line = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = writer.write_all(b"cancel\n");
            let _ = writer.flush();
            return Err("cancelled".to_string());
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                return Err(blocked.unwrap_or_else(|| "ai.ctl closed before done".to_string()));
            }
            Ok(n) if n > MAX_LINE_BYTES => {
                return Err("ai.ctl line too large".to_string());
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(format!("ai.ctl read failed: {error}")),
        }
        let Some(event) = parse_event(&line) else {
            continue;
        };
        // Eventos de uma execução anterior são descartados pelo `run_id`.
        let run_id = JsonValue::from(line.trim())
            .get("run_id")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if run_id != 0 && *expected_run.get_or_insert(run_id) != run_id {
            continue;
        }
        match event {
            AiVoiceEvent::Delta(text) => {
                answer.push_str(&text);
                on_event(AiVoiceEvent::Delta(text));
            }
            AiVoiceEvent::Confirm { text } => {
                blocked.get_or_insert_with(|| "precisa de confirmação no chat".to_string());
                on_event(AiVoiceEvent::Confirm { text });
            }
            AiVoiceEvent::Question { text } => {
                blocked.get_or_insert_with(|| "precisa responder no chat".to_string());
                on_event(AiVoiceEvent::Question { text });
            }
            AiVoiceEvent::Done { content, error } => {
                on_event(AiVoiceEvent::Done {
                    content: content.clone(),
                    error: error.clone(),
                });
                if !content.trim().is_empty() {
                    return Ok(content);
                }
                return Err(error
                    .or(blocked)
                    .unwrap_or_else(|| "empty ai response".to_string()));
            }
        }
    }
}

/// Submete o transcript ao residente e sintetiza a resposta em streaming.
/// `on_text` recebe o texto acumulado para atualizar a UI da voz.
pub fn respond_via_ai(
    transcript: &str,
    tts: &TtsOptions,
    cancel: &Arc<AtomicBool>,
    on_text: &dyn Fn(&str),
) -> Result<String, String> {
    let started = Instant::now();
    let (tx, rx) = sync_channel::<String>(8);
    let tts_cancel = cancel.clone();
    let tts_opts = tts.clone();
    let tts_worker = thread::spawn(move || {
        speak_stream(rx, &tts_opts, &tts_cancel);
    });

    let answer = std::cell::RefCell::new(String::new());
    let pending = std::cell::RefCell::new(String::new());
    let result = submit_voice(transcript, cancel, &|event| {
        if let AiVoiceEvent::Delta(delta) = event {
            answer.borrow_mut().push_str(&delta);
            on_text(&answer.borrow());
            let mut pending = pending.borrow_mut();
            pending.push_str(&delta);
            while let Some((chunk, rest)) = take_chunk(&pending) {
                *pending = rest;
                if tx.send(chunk).is_err() {
                    break;
                }
            }
        }
    });
    let leftover = pending.borrow().clone();
    if !leftover.trim().is_empty() {
        let _ = tx.send(leftover);
    }
    drop(tx);
    let _ = tts_worker.join();
    eprintln!(
        "[voice][timing] ai respond pipeline {:?}",
        started.elapsed()
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_voice_events_and_ignores_ack() {
        assert_eq!(parse_event("ok"), None);
        assert_eq!(
            parse_event(r#"{"event":"delta","run_id":3,"text":"Bras"}"#),
            Some(AiVoiceEvent::Delta("Bras".into()))
        );
        assert_eq!(
            parse_event(r#"{"event":"confirm","run_id":3,"text":"shell?"}"#),
            Some(AiVoiceEvent::Confirm {
                text: "shell?".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"event":"question","run_id":3,"text":"qual?"}"#),
            Some(AiVoiceEvent::Question {
                text: "qual?".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"event":"done","run_id":3,"content":"Brasília.","error":null}"#),
            Some(AiVoiceEvent::Done {
                content: "Brasília.".into(),
                error: None
            })
        );
        assert_eq!(parse_event("not json"), None);
    }

    #[test]
    fn submit_voice_streams_deltas_from_ai_ctl_socket() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("beca-ai-client-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ai.ctl");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line.trim(), r#"submit-voice {"transcript":"oi"}"#);
            stream
                .write_all(
                    b"ok\n{\"event\":\"delta\",\"run_id\":1,\"text\":\"Oi\"}\n{\"event\":\"done\",\"run_id\":1,\"content\":\"Oi!\"}\n",
                )
                .unwrap();
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let events = std::sync::Mutex::new(Vec::<AiVoiceEvent>::new());
        let answer = submit_voice_to(&path, "oi", &cancel, &|event| {
            events.lock().unwrap().push(event);
        })
        .unwrap();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(answer, "Oi!");
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                AiVoiceEvent::Delta("Oi".into()),
                AiVoiceEvent::Done {
                    content: "Oi!".into(),
                    error: None
                }
            ]
        );
    }

    #[test]
    fn submit_voice_reports_ai_ctl_error_ack() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("beca-ai-client-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ai.ctl");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            stream.write_all(b"err empty transcript\n").unwrap();
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let error = submit_voice_to(&path, "oi", &cancel, &|_| {}).unwrap_err();
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(error, "empty transcript");
    }

    #[test]
    fn submit_voice_rejects_empty_and_oversized_transcripts() {
        let cancel = Arc::new(AtomicBool::new(false));
        assert_eq!(
            submit_voice("  ", &cancel, &|_| {}).unwrap_err(),
            "empty transcript"
        );
        let huge = "a".repeat(9000);
        assert_eq!(
            submit_voice(&huge, &cancel, &|_| {}).unwrap_err(),
            "transcript too large"
        );
    }
}

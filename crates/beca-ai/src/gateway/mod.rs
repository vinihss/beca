//! Cliente fino do `office-gateway` (chat + voz unificados).
//!
//! Módulo isolado do contrato local `ai.ctl`: o residente `beca-ai` traduz
//! entradas em `message.send` e eventos do gateway em `VoiceEvent`/estado da UI.

pub mod client;
pub mod proto;
pub mod session_store;
pub mod translate;

pub use client::{GatewayClient, SendOutcome};
pub use proto::{
    GatewayNotification, ModelRef, PermissionAskedPayload, PermissionReply, TERMINAL_EVENTS,
};
pub use session_store::{GatewaySession, GatewaySessionStore, default_path as session_store_path};
pub use translate::{Origin, TurnAction};

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use serde_json::json;
    use tungstenite::{Message, WebSocket, accept};

    use super::client::{GatewayClient, SendOutcome};
    use super::proto::*;
    use super::translate::{Origin, TurnAction, translate};

    struct FakeGateway {
        url: String,
        inject: mpsc::Sender<Envelope>,
        stop: Arc<AtomicBool>,
        threads: Mutex<Vec<JoinHandle<()>>>,
    }

    impl FakeGateway {
        fn start(respond: impl Fn(&Envelope, &mpsc::Sender<Envelope>) + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let stop = Arc::new(AtomicBool::new(false));
            let (inject_tx, inject_rx) = mpsc::channel::<Envelope>();
            let stop_server = stop.clone();
            let thread = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                while !stop_server.load(Ordering::Relaxed) {
                    let Ok((stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    let Ok(ws) = accept(stream) else {
                        continue;
                    };
                    handle_fake_connection(ws, stop_server.clone(), inject_rx, &respond);
                    return;
                }
            });
            Self {
                url,
                inject: inject_tx,
                stop,
                threads: Mutex::new(vec![thread]),
            }
        }

        fn send(&self, envelope: Envelope) {
            self.inject.send(envelope).unwrap();
        }
    }

    impl Drop for FakeGateway {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = self.threads.lock().unwrap().drain(..).for_each(drop);
        }
    }

    fn handle_fake_connection(
        mut ws: WebSocket<TcpStream>,
        stop: Arc<AtomicBool>,
        inject_rx: mpsc::Receiver<Envelope>,
        respond: &(impl Fn(&Envelope, &mpsc::Sender<Envelope>) + Send + 'static),
    ) {
        let (out_tx, out_rx) = mpsc::channel::<Envelope>();
        let _ = ws.get_mut().set_read_timeout(None);
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            for envelope in out_rx.try_iter().chain(inject_rx.try_iter()) {
                let Ok(text) = serde_json::to_string(&envelope) else {
                    continue;
                };
                if ws.send(Message::Text(text.into())).is_err() {
                    return;
                }
            }
            match ws.read() {
                Ok(Message::Text(text)) => {
                    let Ok(envelope) = serde_json::from_str::<Envelope>(&text) else {
                        continue;
                    };
                    respond(&envelope, &out_tx);
                }
                Ok(Message::Close(_)) => break,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
                Err(_) => break,
                Ok(_) => {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
            }
        }
        let _ = ws.close(None);
    }

    fn reply_to(kind: &str, id: Option<String>, payload: serde_json::Value) -> Envelope {
        Envelope {
            kind: kind.to_string(),
            id,
            payload: Some(payload),
            trace_id: None,
        }
    }

    fn ok_envelope(id: Option<String>) -> Envelope {
        reply_to(TYPE_AUTH_OK, id, json!({"client_id": "client-1"}))
    }

    fn new_client(url: &str, timeout_ms: u64) -> GatewayClient {
        let client = GatewayClient::new(url, "segredo", Duration::from_millis(timeout_ms), None);
        client.connect().unwrap();
        client
    }

    #[test]
    fn auth_ok_and_auth_error() {
        let bad = FakeGateway::start(|env, out| {
            if env.kind == TYPE_AUTH {
                out.send(reply_to(
                    TYPE_AUTH_ERROR,
                    env.id.clone(),
                    json!({"reason": "invalid token"}),
                ))
                .unwrap();
            }
        });
        let client = GatewayClient::new(&bad.url, "errada", Duration::from_secs(1), None);
        let error = client.connect().unwrap_err().to_string();
        assert!(error.contains("invalid token"), "unexpected error: {error}");
        assert!(!client.is_connected());
        client.disconnect();

        let good = FakeGateway::start(|env, out| {
            if env.kind == TYPE_AUTH {
                out.send(ok_envelope(env.id.clone())).unwrap();
            }
        });
        let client = GatewayClient::new(&good.url, "segredo", Duration::from_secs(5), None);
        assert_eq!(client.connect().unwrap(), "client-1");
        assert_eq!(client.client_id().as_deref(), Some("client-1"));
        assert!(client.is_connected());
        client.disconnect();
    }

    #[test]
    fn request_timeout_is_bounded() {
        let fake = FakeGateway::start(|env, out| {
            if env.kind == TYPE_AUTH {
                out.send(ok_envelope(env.id.clone())).unwrap();
            }
            // session.create nunca é respondido
        });
        let client = new_client(&fake.url, 120);
        let started = std::time::Instant::now();
        let error = client
            .create_session("Beca", "office/office-assistant", None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("timed out"), "unexpected error: {error}");
        assert!(started.elapsed() < Duration::from_secs(1));
        client.disconnect();
    }
}

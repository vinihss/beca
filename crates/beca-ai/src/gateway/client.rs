//! Cliente WebSocket síncrono do `office-gateway`.
//!
//! Uma única thread possui o `WebSocket` e faz o multiplexamento:
//! - escreve frames enfileirados por `request()` antes de cada leitura;
//! - entrega respostas correlacionadas por `id` aos slots pendentes;
//! - publica eventos assíncronos num canal limitado.
//!
//! Isso garante que o reader **nunca** bloqueie em round-trips de permissão
//! (ver ADR-020 `gateway-ws-read-dispatch-split` no repo `office-agent`).

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket, client};

use crate::gateway::proto::*;

const EVENT_QUEUE_CAPACITY: usize = 256;
const READ_POLL_MS: u64 = 50;

#[derive(Default)]
struct ConnectionState {
    /// Respostas recebidas do gateway, indexadas pelo `id` da request.
    responses: HashMap<String, Envelope>,
    /// Requests em voo aguardando resposta.
    pending: HashMap<String, ()>,
    next_id: u64,
    client_id: Option<String>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<ConnectionState>,
    out_tx: Mutex<Option<mpsc::SyncSender<String>>>,
    conn_stop: Mutex<Option<Arc<AtomicBool>>>,
}

/// Cliente de uma conexão WS autenticada com o gateway.
pub struct GatewayClient {
    url: String,
    token: String,
    request_timeout: Duration,
    connect_timeout: Duration,
    reconnect_base: Duration,
    reconnect_max: Duration,
    events_tx: Mutex<mpsc::SyncSender<GatewayNotification>>,
    inner: Arc<Inner>,
    shutdown: Arc<AtomicBool>,
    io_thread: Mutex<Option<JoinHandle<()>>>,
}

/// Resultado de `message.send`: aceito (turno em curso) ou fast reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    Sent,
    FastReply(String),
}

impl GatewayClient {
    /// Normaliza a URL (anexa `/ws` quando não há path) e configura timeouts.
    pub fn new(url: &str, token: &str, request_timeout: Duration) -> Self {
        let trimmed = url.trim().trim_end_matches('/');
        let without_scheme = trimmed
            .rsplit_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(trimmed);
        let url = if trimmed.contains("://") && !without_scheme.contains('/') {
            format!("{trimmed}{DEFAULT_PATH}")
        } else {
            trimmed.to_string()
        };
        let (events_tx, _) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        Self {
            url,
            token: token.to_string(),
            request_timeout,
            connect_timeout: Duration::from_secs(5),
            reconnect_base: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(30),
            events_tx: Mutex::new(events_tx),
            inner: Arc::new(Inner::default()),
            shutdown: Arc::new(AtomicBool::new(false)),
            io_thread: Mutex::new(None),
        }
    }

    /// Ajusta backoff de reconexão (padrão 1 s → 30 s).
    pub fn with_reconnect_backoff(mut self, base: Duration, max: Duration) -> Self {
        self.reconnect_base = base;
        self.reconnect_max = max;
        self
    }

    /// Canal limitado de eventos assíncronos do gateway. Chamar antes de `connect()`.
    pub fn events(&self) -> mpsc::Receiver<GatewayNotification> {
        let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        *self.events_tx.lock().unwrap() = tx;
        rx
    }

    pub fn is_connected(&self) -> bool {
        self.inner.out_tx.lock().unwrap().is_some()
    }

    pub fn client_id(&self) -> Option<String> {
        self.inner.state.lock().unwrap().client_id.clone()
    }

    /// Abre socket, autentica (`auth` → `auth.ok`) e inicia a thread de I/O.
    pub fn connect(&self) -> Result<String> {
        self.disconnect();
        self.shutdown.store(false, Ordering::Relaxed);

        let ws = self.open_socket()?;
        let (out_tx, out_rx) = mpsc::sync_channel::<String>(64);
        let conn_stop = Arc::new(AtomicBool::new(false));
        {
            *self.inner.out_tx.lock().unwrap() = Some(out_tx);
            *self.inner.conn_stop.lock().unwrap() = Some(conn_stop.clone());
        }

        let io_inner = self.inner.clone();
        let io_events = self.events_tx.lock().unwrap().clone();
        let io_stop = conn_stop.clone();
        let handle = thread::spawn(move || {
            io_loop(ws, out_rx, io_events, io_inner, io_stop);
        });
        *self.io_thread.lock().unwrap() = Some(handle);

        let response = match self.request(
            TYPE_AUTH,
            AuthPayload {
                token: self.token.clone(),
            },
        ) {
            Ok(response) => response,
            Err(error) => {
                self.disconnect();
                return Err(error);
            }
        };
        if response.kind != TYPE_AUTH_OK {
            self.disconnect();
            bail!("unexpected auth response: {}", response.kind);
        }
        let ok: AuthOkPayload = match serde_json::from_value(response.payload_value()) {
            Ok(ok) => ok,
            Err(error) => {
                self.disconnect();
                return Err(error).context("invalid auth.ok payload");
            }
        };
        self.inner.state.lock().unwrap().client_id = Some(ok.client_id.clone());
        Ok(ok.client_id)
    }

    pub fn ensure_connected(&self) -> Result<()> {
        if self.is_connected() {
            return Ok(());
        }
        self.connect().map(|_| ())
    }

    /// Reconecta com backoff exponencial (1 s → 30 s + jitter) até `stop`.
    pub fn reconnect_loop(&self, stop: &Arc<AtomicBool>) -> Result<()> {
        let mut backoff = self.reconnect_base;
        while !stop.load(Ordering::Relaxed) {
            match self.connect() {
                Ok(_) => return Ok(()),
                Err(error) => {
                    eprintln!("[gateway] connect failed: {error}");
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.subsec_millis() as u64)
                        .unwrap_or(0);
                    let half = (backoff.as_millis() as u64 / 2).max(1);
                    let jitter = Duration::from_millis(nanos % half);
                    thread::sleep(backoff + jitter);
                    backoff = (backoff * 2).min(self.reconnect_max);
                }
            }
        }
        Ok(())
    }

    pub fn create_session(
        &self,
        title: &str,
        agent: &str,
        model: Option<ModelRef>,
    ) -> Result<String> {
        let response = self.request(
            TYPE_SESSION_CREATE,
            SessionCreatePayload {
                title: title.to_string(),
                agent: Some(agent.to_string()),
                model,
            },
        )?;
        if response.kind != TYPE_SESSION_CREATED {
            bail!("unexpected session.create response: {}", response.kind);
        }
        let created: SessionCreatedPayload = serde_json::from_value(response.payload_value())
            .context("invalid session.created payload")?;
        Ok(created.session_id)
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionInfo>> {
        let response = self.request(TYPE_SESSION_LIST, SessionListPayload::default())?;
        if response.kind != TYPE_SESSION_LIST_RESULT {
            bail!("unexpected session.list response: {}", response.kind);
        }
        let result: SessionListResultPayload = serde_json::from_value(response.payload_value())
            .context("invalid session.list.result payload")?;
        Ok(result.sessions)
    }

    pub fn destroy_session(&self, session_id: &str) -> Result<()> {
        // O gateway não tem resposta dedicada: erros chegam como `error` ou
        // `session.error` e são tratados em `request`.
        self.request(
            TYPE_SESSION_DESTROY,
            SessionDestroyPayload {
                session_id: session_id.to_string(),
            },
        )?;
        Ok(())
    }

    pub fn send_message(&self, session_id: &str, agent: &str, text: &str) -> Result<SendOutcome> {
        let response = self.request(
            TYPE_MESSAGE_SEND,
            MessageSendPayload {
                session_id: session_id.to_string(),
                agent: agent.to_string(),
                model: None,
                parts: vec![MessagePart {
                    kind: "text".into(),
                    text: text.to_string(),
                }],
            },
        )?;
        match response.kind.as_str() {
            TYPE_MESSAGE_SENT => Ok(SendOutcome::Sent),
            TYPE_FAST_REPLY => {
                let reply: FastReplyPayload = serde_json::from_value(response.payload_value())
                    .context("invalid message.fast_reply payload")?;
                Ok(SendOutcome::FastReply(reply.text))
            }
            other => bail!("unexpected message.send response: {other}"),
        }
    }

    pub fn respond_permission(
        &self,
        session_id: &str,
        request_id: &str,
        reply: PermissionReply,
    ) -> Result<()> {
        let response = self.request(
            TYPE_PERMISSION_RESPOND,
            PermissionRespondPayload {
                session_id: session_id.to_string(),
                request_id: request_id.to_string(),
                response: reply.as_str().to_string(),
            },
        )?;
        if response.kind != TYPE_PERMISSION_RESPONDED {
            bail!("unexpected permission.respond response: {}", response.kind);
        }
        let acked: PermissionRespondedPayload = serde_json::from_value(response.payload_value())
            .context("invalid permission.responded payload")?;
        if !acked.ok {
            bail!("gateway rejected permission response");
        }
        Ok(())
    }

    /// Encerra a conexão. Não faz `join()` bloqueante na thread de I/O porque
    /// o `WebSocket::read()` síncrono do tungstenite pode permanecer bloqueado
    /// além do `read_timeout` do socket subjacente; a thread encerra sozinha ao
    /// detectar `conn_stop` ou `out_tx = None` no próximo ciclo de leitura.
    pub fn disconnect(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        {
            *self.inner.out_tx.lock().unwrap() = None;
            *self.inner.conn_stop.lock().unwrap() = None;
            self.inner.state.lock().unwrap().pending.clear();
        }
        let _ = self.io_thread.lock().unwrap().take();
    }

    fn open_socket(&self) -> Result<WebSocket<TcpStream>> {
        let request = self
            .url
            .clone()
            .into_client_request()
            .with_context(|| format!("invalid gateway url: {}", self.url))?;
        let host = request
            .uri()
            .host()
            .context("gateway url missing host")?
            .to_string();
        let port = request.uri().port_u16().unwrap_or(80);
        let mut last_error = None;
        for addr in (host.as_str(), port)
            .to_socket_addrs()
            .with_context(|| format!("resolve gateway host {host}"))?
        {
            match TcpStream::connect_timeout(&addr, self.connect_timeout) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(Duration::from_millis(READ_POLL_MS)))?;
                    let (socket, _) = client(request, stream)
                        .map_err(|e| anyhow::anyhow!("gateway ws handshake failed: {e}"))?;
                    return Ok(socket);
                }
                Err(error) => last_error = Some(error),
            }
        }
        bail!(
            "gateway ws connect failed: {}",
            last_error
                .map(|e| e.to_string())
                .unwrap_or_else(|| "no address".into())
        );
    }

    fn request<T: Serialize>(&self, kind: &str, payload: T) -> Result<Envelope> {
        let (out_tx, id) = {
            let out_tx = self
                .inner
                .out_tx
                .lock()
                .unwrap()
                .clone()
                .context("gateway not connected")?;
            let mut state = self.inner.state.lock().unwrap();
            let id = {
                state.next_id += 1;
                format!("r{}", state.next_id)
            };
            state.pending.insert(id.clone(), ());
            (out_tx, id)
        };
        let cleanup = || {
            let mut state = self.inner.state.lock().unwrap();
            state.pending.remove(&id);
            state.responses.remove(&id);
        };
        let envelope = match Envelope::request(kind, id.clone(), payload) {
            Ok(envelope) => envelope,
            Err(error) => {
                cleanup();
                bail!("gateway encode {kind} failed: {error}");
            }
        };
        let text = match serde_json::to_string(&envelope) {
            Ok(text) => text,
            Err(error) => {
                cleanup();
                bail!("gateway serialize {kind} failed: {error}");
            }
        };
        if out_tx.try_send(text).is_err() {
            cleanup();
            bail!("gateway io thread is gone during {kind}");
        }
        let start = Instant::now();
        loop {
            if start.elapsed() >= self.request_timeout {
                cleanup();
                bail!("gateway request {kind} timed out");
            }
            let response = {
                let mut state = self.inner.state.lock().unwrap();
                state.responses.remove(&id)
            };
            if let Some(response) = response {
                if response.kind == TYPE_ERROR {
                    let err: ErrorPayload = serde_json::from_value(response.payload_value())
                        .unwrap_or(ErrorPayload {
                            code: "UNKNOWN".into(),
                            message: "gateway error".into(),
                        });
                    bail!("gateway error {}: {}", err.code, err.message);
                }
                if response.kind == TYPE_SESSION_ERROR {
                    let err: SessionErrorPayload = serde_json::from_value(response.payload_value())
                        .unwrap_or(SessionErrorPayload {
                            session_id: None,
                            error: "session error".into(),
                        });
                    bail!("gateway session error: {}", err.error);
                }
                if response.kind == TYPE_AUTH_ERROR {
                    let err: AuthErrorPayload = serde_json::from_value(response.payload_value())
                        .unwrap_or(AuthErrorPayload {
                            reason: "auth failed".into(),
                        });
                    bail!("gateway auth error: {}", err.reason);
                }
                return Ok(response);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for GatewayClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn io_loop(
    mut ws: WebSocket<TcpStream>,
    out_rx: mpsc::Receiver<String>,
    events: mpsc::SyncSender<GatewayNotification>,
    inner: Arc<Inner>,
    conn_stop: Arc<AtomicBool>,
) {
    loop {
        if conn_stop.load(Ordering::Relaxed) {
            break;
        }
        // Envia frames pendentes antes de tentar ler (nunca bloqueia na escrita).
        while let Ok(text) = out_rx.try_recv() {
            if ws.send(Message::Text(text.into())).is_err() {
                break;
            }
        }
        // Verifica parada antes de tentar ler, para nunca bloquear em
        // `ws.read()` quando a conexão está sendo encerrada.
        if conn_stop.load(Ordering::Relaxed) {
            break;
        }
        // Modo não-bloqueante: `ws.read()` retorna imediatamente com
        // `WouldBlock`/`TimedOut` quando não há dados, permitindo verificar
        // `conn_stop` entre leituras sem travar a thread.
        let _ = ws.get_mut().set_read_timeout(None);
        match ws.read() {
            Ok(Message::Text(text)) => {
                let Ok(envelope) = serde_json::from_str::<Envelope>(&text) else {
                    continue;
                };
                let responded_id = envelope.id.clone();
                if let Some(id) = responded_id.as_deref() {
                    let mut state = inner.state.lock().unwrap();
                    state.pending.remove(id);
                    state.responses.insert(id.to_string(), envelope);
                    continue;
                }
                if let Some(notification) = envelope.into_notification()
                    && events.try_send(notification).is_err()
                {
                    eprintln!("[gateway] event queue full, dropping notification");
                }
            }
            Ok(Message::Ping(data)) => {
                if ws.send(Message::Pong(data)).is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) => break,
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if conn_stop.load(Ordering::Relaxed) {
                    break;
                }
                continue;
            }
            Err(_) => break,
            Ok(_) => {
                if conn_stop.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
        // Pequena pausa para evitar spin-lock e ceder tempo de CPU a outras
        // threads (ex.: o pump de requests que faz polling em `state.responses`).
        thread::sleep(Duration::from_millis(1));
    }
    let _ = ws.close(None);
    // Conexão morta: falha rápida dos requests pendentes e limpa o ponteiro
    // compartilhado para que `ensure_connected()` reconecte.
    let mut state = inner.state.lock().unwrap();
    state.pending.clear();
    state.responses.clear();
    drop(state);
    let mut out_tx = inner.out_tx.lock().unwrap();
    if out_tx.is_none() {
        return;
    }
    let mut stop = inner.conn_stop.lock().unwrap();
    if stop
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &conn_stop))
    {
        *out_tx = None;
        *stop = None;
    }
}

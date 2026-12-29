use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{ComponentHandle, Global, ModelRc, VecModel, Weak};

use beca_core::config::AiModuleConfig;
use beca_ui::AiMessage as UiMessage;
use beca_ui::{AiHistoryWindow, AiPromptWindow, AiTool as UiTool};

use crate::gateway::client::{GatewayClient, SendOutcome};
use crate::gateway::proto::{
    GatewayNotification, ModelRef, PermissionAskedPayload, PermissionReply,
};
use crate::gateway::session_store::{GatewaySession, GatewaySessionStore};
use crate::gateway::translate::{Origin, TurnAction, translate};
use crate::server::{ControlEvent, VoiceEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputOrigin {
    Text,
    Voice,
}

impl InputOrigin {
    fn is_voice(self) -> bool {
        matches!(self, Self::Voice)
    }
}

fn send_voice_done(
    events: Option<&mpsc::Sender<VoiceEvent>>,
    content: String,
    error: Option<String>,
) {
    if let Some(events) = events {
        let _ = events.send(VoiceEvent::Done {
            run_id: 0,
            content,
            error,
        });
    }
}

/// O gateway/opencode pode perder sessões (reinício ou reconciliação do backend)
/// enquanto o `gateway_session.json` local ainda aponta para o ID antigo.
fn is_session_not_found(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("sessionnotfounderror")
        || lower.contains("session not found")
        || lower.contains("unknown session")
        || (lower.contains("post_failed") && lower.contains("404"))
}

fn create_and_store_session(
    client: &GatewayClient,
    state: &Shared,
    store: &GatewaySessionStore,
    title: &str,
    agent: &str,
    model: Option<ModelRef>,
) -> Result<String> {
    let new_id = client.create_session(title, agent, model)?;
    store.save(&GatewaySession {
        session_id: new_id.clone(),
        title: title.to_string(),
    })?;
    state.lock().unwrap().session_id = Some(new_id.clone());
    Ok(new_id)
}

/// Valida a sessão retomada do store contra a tabela do gateway; se ela não
/// existir mais, cria uma nova antes de enviar a mensagem.
fn ensure_gateway_session(
    client: &GatewayClient,
    state: &Shared,
    store: &GatewaySessionStore,
    title: &str,
    agent: &str,
    model: Option<ModelRef>,
) -> Result<String> {
    let existing = state.lock().unwrap().session_id.clone();
    if let Some(id) = existing {
        match client.list_sessions() {
            Ok(sessions) if sessions.iter().any(|s| s.id == id) => return Ok(id),
            Ok(_) => eprintln!("[ai] sessão {} ausente no gateway; criando nova", id),
            Err(_) => return Ok(id), // retry em `send_message` cobre falhas transitórias
        }
    }
    create_and_store_session(client, state, store, title, agent, model)
}

/// Envia a mensagem e, se a sessão tiver sumido entre a validação e o envio,
/// recria a sessão e retenta uma vez.
fn send_with_session_recovery(
    client: &GatewayClient,
    session_id: &str,
    state: &Shared,
    store: &GatewaySessionStore,
    title: &str,
    agent: &str,
    model: Option<ModelRef>,
    text: &str,
) -> Result<(String, SendOutcome)> {
    match client.send_message(session_id, agent, text) {
        Ok(outcome) => Ok((session_id.to_string(), outcome)),
        Err(error) if is_session_not_found(&error.to_string()) => {
            eprintln!("[ai] sessão inválida no envio; recriando: {error}");
            let new_id = create_and_store_session(client, state, store, title, agent, model)?;
            let outcome = client.send_message(&new_id, agent, text)?;
            Ok((new_id, outcome))
        }
        Err(error) => Err(error),
    }
}

struct SharedState {
    config: AiModuleConfig,
    max_messages: usize,
    cancel: Arc<AtomicBool>,
    streaming: Arc<AtomicBool>,
    /// Identificador da execução atual; eventos de execuções antigas são
    /// ignorados (ex.: após cancelar).
    run_id: u64,
    /// Canal para responder a um pedido de confirmação de ferramenta.
    confirm_responder: Option<mpsc::Sender<PermissionReply>>,
    confirm_text: String,
    /// Sessão e request da permissão pendente (para responder Reject ao
    /// gateway em caso de cancelamento antes da UI decidir).
    pending_permission_session_id: Option<String>,
    pending_permission_request_id: Option<String>,
    /// Canal e texto de uma pergunta (`question`) aguardando resposta.
    question_responder: Option<mpsc::Sender<Option<String>>>,
    question_text: String,
    question_options: Vec<String>,
    question_free_text: bool,
    /// Espelho efêmero do histórico da UI (não é fonte de verdade; a fonte é o gateway).
    transcript: Vec<UiMessage>,
    /// Cliente WS do `office-gateway` (conexão reusada entre turnos).
    gateway_client: Arc<GatewayClient>,
    /// Canal de eventos assíncronos do gateway (estabelecido em `run()`).
    events_rx: Arc<Mutex<mpsc::Receiver<GatewayNotification>>>,
    /// `session_id` da sessão ativa no gateway (carregado do store ou criado).
    session_id: Option<String>,
    /// Texto acumulado do turno atual (para `done` e retransmissão).
    partial: String,
    tx: mpsc::Sender<(u64, StreamEvent)>,
    /// Janela de configuração do chat aberta/fechada.
    config_open: bool,
    /// Aba ativa: "conversa" | "historico".
    active_tab: String,
}

type Shared = Arc<Mutex<SharedState>>;

enum StreamEvent {
    Delta(String),
    PermissionAsked {
        asked: PermissionAskedPayload,
        reply_tx: mpsc::Sender<PermissionReply>,
    },
    Done {
        content: String,
        error: Option<String>,
    },
}

type PromptWeak = Weak<AiPromptWindow>;
type HistoryWeak = Weak<AiHistoryWindow>;

pub fn run(resident: bool) -> Result<()> {
    let cfg = beca_core::config::load().config.modules.ai.clone();
    let monitor = focused_monitor();
    let queue: Rc<RefCell<VecDeque<Rc<MinimalSoftwareWindow>>>> =
        Rc::new(RefCell::new(VecDeque::new()));
    beca_layer_shell::install_platform(queue.clone());

    let prompt_window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    queue.borrow_mut().push_back(prompt_window.clone());
    let history_window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    queue.borrow_mut().push_back(history_window.clone());

    let prompt = AiPromptWindow::new().context("AiPromptWindow")?;
    let history = AiHistoryWindow::new().context("AiHistoryWindow")?;
    apply_theme(&prompt, &history);
    prompt.hide()?;
    history.hide()?;

    let store = GatewaySessionStore::new();
    let saved_session = store.load().ok().flatten();
    let session_id = saved_session.as_ref().map(|s| s.session_id.clone());

    let request_timeout = Duration::from_secs(cfg.request_timeout_secs);
    let model = if !cfg.model_provider.is_empty() && !cfg.model_id.is_empty() {
        Some(ModelRef {
            provider_id: cfg.model_provider.clone(),
            model_id: cfg.model_id.clone(),
        })
    } else {
        None
    };
    let gateway_client = Arc::new(GatewayClient::new(
        &cfg.gateway_url,
        &cfg.resolved_gateway_token(),
        request_timeout,
        model,
    ));
    // Estabelece o canal de eventos ANTES de qualquer `connect()`, para que o
    // reader do gateway capture este sender (veja `client.rs`).
    let events_rx = Arc::new(Mutex::new(gateway_client.events()));

    let (tx, rx) = mpsc::channel::<(u64, StreamEvent)>();
    let max_messages = cfg.max_messages;
    let state: Shared = Arc::new(Mutex::new(SharedState {
        config: cfg.clone(),
        max_messages,
        cancel: Arc::new(AtomicBool::new(false)),
        streaming: Arc::new(AtomicBool::new(false)),
        run_id: 0,
        confirm_responder: None,
        confirm_text: String::new(),
        pending_permission_session_id: None,
        pending_permission_request_id: None,
        question_responder: None,
        question_text: String::new(),
        question_options: Vec::new(),
        question_free_text: true,
        transcript: Vec::new(),
        gateway_client,
        events_rx,
        session_id,
        partial: String::new(),
        tx,
        config_open: false,
        active_tab: "conversa".into(),
    }));

    let prompt_weak = prompt.as_weak();
    let history_weak = history.as_weak();
    let visible = Arc::new(AtomicBool::new(false));

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        prompt.on_submit(move |text| {
            submit(&state, &prompt_weak, &history_weak, text.into());
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        prompt.on_cancel_requested(move || cancel(&state, &prompt_weak, &history_weak));
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_new_session_requested(move || {
            let state = state.clone();
            let prompt_weak = prompt_weak.clone();
            let history_weak = history_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                new_session(
                    &state,
                    &prompt_weak,
                    &history_weak,
                    &GatewaySessionStore::new(),
                );
            });
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_confirm_allow(move || {
            respond_confirm(&state, &prompt_weak, &history_weak, true);
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_confirm_deny(move || {
            respond_confirm(&state, &prompt_weak, &history_weak, false);
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_question_answer(move |answer| {
            answer_question(&state, &prompt_weak, &history_weak, answer.into());
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_config_requested(move || {
            let state = state.clone();
            let prompt_weak = prompt_weak.clone();
            let history_weak = history_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let (Some(prompt), Some(history)) = (prompt_weak.upgrade(), history_weak.upgrade()) {
                    let mut shared = state.lock().unwrap();
                    shared.config_open = !shared.config_open;
                    history.set_config_open(shared.config_open);
                    refresh_ui(&prompt, &history, &shared);
                }
            });
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_tab_selected(move |tab| {
            let state = state.clone();
            let prompt_weak = prompt_weak.clone();
            let history_weak = history_weak.clone();
            let tab = tab.to_string();
            let _ = slint::invoke_from_event_loop(move || {
                if let (Some(prompt), Some(history)) = (prompt_weak.upgrade(), history_weak.upgrade()) {
                    let mut shared = state.lock().unwrap();
                    shared.active_tab = tab.clone();
                    history.set_active_tab(tab.into());
                    refresh_ui(&prompt, &history, &shared);
                }
            });
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_tools_toggle(move || {
            let Some(history) = history_weak.upgrade() else {
                return;
            };
            let open = !history.get_tools_open();
            history.set_tools_open(open);
            if open && let Some(prompt) = prompt_weak.upgrade() {
                let shared = state.lock().unwrap();
                refresh_ui(&prompt, &history, &shared);
            }
        });
    }

    {
        let state = state.clone();
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        history.on_tool_toggled(move |_name, _enabled| {
            // Tools MCP pertencem ao gateway/opencode; no beca são só exibição.
            if let (Some(prompt), Some(history)) = (prompt_weak.upgrade(), history_weak.upgrade()) {
                let shared = state.lock().unwrap();
                refresh_ui(&prompt, &history, &shared);
            }
        });
    }

    {
        let prompt_weak = prompt_weak.clone();
        let history_weak = history_weak.clone();
        let visible = visible.clone();
        history.on_close_requested(move || {
            visible.store(false, Ordering::Relaxed);
            if let Some(history) = history_weak.upgrade() {
                let _ = history.hide();
            }
            if let Some(prompt) = prompt_weak.upgrade() {
                let _ = prompt.hide();
            }
        });
    }

    refresh_ui(&prompt, &history, &state.lock().unwrap());

    let quit = Arc::new(AtomicBool::new(false));
    let (control_tx, control_rx) = mpsc::channel::<ControlEvent>();
    let stop = quit.clone();
    let ui_state = state.clone();
    let ui_prompt = prompt_weak.clone();
    let ui_history = history_weak.clone();
    let ui_pump = thread::spawn(move || {
        // Watchdog: se `streaming` ficar travado em `true` por mais de 60 s sem
        // nenhum evento, reseta automaticamente para desbloquear a UI.
        let streaming_since = std::sync::Arc::new(std::sync::Mutex::new(None::<Instant>));
        let streaming_since_ui = streaming_since.clone();
        while !stop.load(Ordering::Relaxed) {
            let should_reset = {
                if let Ok(guard) = streaming_since.lock() {
                    if let Some(instant) = *guard {
                        instant.elapsed() > Duration::from_secs(60)
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if should_reset {
                if let Ok(mut guard) = streaming_since.lock() {
                    *guard = None;
                }
                if let Ok(mut shared) = ui_state.lock() {
                    if shared.streaming.load(Ordering::Relaxed) {
                        eprintln!("[ai] watchdog: resetting stuck streaming");
                        shared.streaming.store(false, Ordering::Relaxed);
                        shared.partial.clear();
                    }
                }
                if let (Some(prompt), Some(history)) = (ui_prompt.upgrade(), ui_history.upgrade()) {
                    let shared = ui_state.lock().unwrap();
                    refresh_ui(&prompt, &history, &shared);
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok((run_id, event)) => {
                    let state = ui_state.clone();
                    let prompt_weak = ui_prompt.clone();
                    let history_weak = ui_history.clone();
                    let streaming_since_for_ui = streaming_since_ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let mut shared = state.lock().unwrap();
                        if shared.run_id != run_id {
                            return;
                        }
                        if shared.streaming.load(Ordering::Relaxed) {
                            *streaming_since_for_ui.lock().unwrap() = Some(Instant::now());
                        }
                        match event {
                            StreamEvent::Delta(content) => {
                                shared.partial = content.clone();
                                if shared
                                    .transcript
                                    .last()
                                    .is_some_and(|m| m.role == "assistant" && m.streaming)
                                {
                                    if let Some(last) = shared.transcript.last_mut() {
                                        last.content = content.into();
                                    }
                                } else {
                                    shared.transcript.push(UiMessage {
                                        role: "assistant".into(),
                                        content: content.into(),
                                        streaming: true,
                                    });
                                }
                            }
                            StreamEvent::PermissionAsked { asked, reply_tx } => {
                                let args =
                                    truncate_text(&asked.prompt.as_deref().unwrap_or(""), 160);
                                shared.confirm_text = truncate_text(
                                    &format!("{}\n{}\nPermitir ou negar?", asked.tool, args),
                                    320,
                                );
                                shared.confirm_responder = Some(reply_tx);
                                shared.pending_permission_session_id =
                                    Some(shared.session_id.clone().unwrap_or_default());
                                shared.pending_permission_request_id =
                                    Some(asked.request_id.clone());
                            }
                            StreamEvent::Done { content, error } => {
                                *streaming_since_for_ui.lock().unwrap() = None;
                                shared.confirm_responder = None;
                                shared.confirm_text.clear();
                                shared.question_responder = None;
                                shared.question_text.clear();
                                shared.question_options.clear();
                                shared.question_free_text = true;
                                shared.streaming.store(false, Ordering::Relaxed);
                                if let Some(error) = error {
                                    // Log detalhado no console
                                    eprintln!("[ai] erro no turno: {error}");
                                    // Mostra o erro na tela (mesmo sem conteúdo anterior)
                                    shared.transcript.push(UiMessage {
                                        role: "assistant".into(),
                                        content: format!("⚠️ Erro: {error}").into(),
                                        streaming: false,
                                    });
                                }
                                if !content.trim().is_empty() {
                                    shared.transcript.push(UiMessage {
                                        role: "assistant".into(),
                                        content: content.into(),
                                        streaming: false,
                                    });
                                }
                                shared.partial.clear();
                            }
                        }
                        if let (Some(prompt), Some(history)) =
                            (prompt_weak.upgrade(), history_weak.upgrade())
                        {
                            refresh_ui(&prompt, &history, &shared);
                        }
                    });
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let stop = quit.clone();
    let control_pump = thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match control_rx.recv_timeout(Duration::from_millis(20)) {
                Ok(ControlEvent::NewSession) => {
                    let state = state.clone();
                    let prompt_weak = prompt_weak.clone();
                    let history_weak = history_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        new_session(
                            &state,
                            &prompt_weak,
                            &history_weak,
                            &GatewaySessionStore::new(),
                        );
                    });
                }
                Ok(ControlEvent::Cancel) => {
                    let state = state.clone();
                    let prompt_weak = prompt_weak.clone();
                    let history_weak = history_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        cancel(&state, &prompt_weak, &history_weak);
                    });
                }
                Ok(ControlEvent::SubmitVoice { transcript, events }) => {
                    let state = state.clone();
                    let prompt_weak = prompt_weak.clone();
                    let history_weak = history_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        submit_inner(
                            &state,
                            &prompt_weak,
                            &history_weak,
                            transcript,
                            InputOrigin::Voice,
                            Some(events),
                        );
                    });
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    let server = if resident {
        Some(crate::server::serve(
            quit.clone(),
            &prompt,
            &history,
            visible.clone(),
            control_tx,
        )?)
    } else {
        None
    };

    let result = beca_layer_shell::run_ai_surfaces(
        prompt_window,
        history_window,
        quit.clone(),
        visible,
        beca_layer_shell::AiSurfaceOptions {
            prompt_width: cfg.prompt_width,
            prompt_height: cfg.prompt_height,
            sidebar_width: cfg.sidebar_width,
            sidebar_height: cfg.sidebar_height,
            margin: cfg.margin,
            output_name: monitor.as_ref().map(|m| m.name.clone()),
            output_width: monitor.as_ref().map(|m| m.width).unwrap_or(1920),
            output_height: monitor.as_ref().map(|m| m.height).unwrap_or(1080),
        },
    );
    quit.store(true, Ordering::Relaxed);
    let _ = ui_pump.join();
    let _ = control_pump.join();
    if let Some(server) = server {
        server.close();
    }
    result.map_err(anyhow::Error::msg)
}

fn submit(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak, text: String) {
    submit_inner(state, prompt, history, text, InputOrigin::Text, None);
}

fn submit_inner(
    state: &Shared,
    prompt: &PromptWeak,
    history: &HistoryWeak,
    text: String,
    origin: InputOrigin,
    voice_events: Option<mpsc::Sender<VoiceEvent>>,
) {
    let text = text.trim().to_string();
    if text.is_empty() {
        send_voice_done(
            voice_events.as_ref(),
            String::new(),
            Some("empty transcript".into()),
        );
        return;
    }
    if origin.is_voice() {
        let busy = {
            let shared = state.lock().unwrap();
            shared.streaming.load(Ordering::Relaxed)
                || shared.confirm_responder.is_some()
                || shared.question_responder.is_some()
        };
        if busy {
            send_voice_done(
                voice_events.as_ref(),
                String::new(),
                Some("aguarde a confirmação no chat".into()),
            );
            return;
        }
    }
    {
        let shared = state.lock().unwrap();
        if origin == InputOrigin::Text && shared.confirm_responder.is_some() {
            let normalized = text.to_lowercase();
            let answer = match normalized.as_str() {
                "sim" | "s" | "yes" | "y" | "permitir" | "allow" => Some(true),
                "nao" | "não" | "n" | "no" | "negar" | "neg" | "deny" => Some(false),
                _ => None,
            };
            drop(shared);
            if let Some(allow) = answer {
                respond_confirm(state, prompt, history, allow);
            }
            return;
        }
        if origin == InputOrigin::Text && shared.question_responder.is_some() {
            let free_text = shared.question_free_text;
            drop(shared);
            if free_text {
                answer_question(state, prompt, history, text);
            }
            return;
        }
    }
    let state_clone = state.clone();
    let (run_id, client, events_rx, config, cancel, tx) = {
        let mut shared = state.lock().unwrap();
        if shared.streaming.load(Ordering::Relaxed) {
            send_voice_done(
                voice_events.as_ref(),
                String::new(),
                Some("assistente ocupado".into()),
            );
            return;
        }
        shared.transcript.push(UiMessage {
            role: "user".into(),
            content: text.clone().into(),
            streaming: false,
        });
        shared.cancel.store(false, Ordering::Relaxed);
        shared.streaming.store(true, Ordering::Relaxed);
        shared.run_id += 1;
        let run_id = shared.run_id;
        (
            run_id,
            shared.gateway_client.clone(),
            shared.events_rx.clone(),
            shared.config.clone(),
            shared.cancel.clone(),
            shared.tx.clone(),
        )
    };

    let is_voice = origin.is_voice();
    let session_title = config.session_title.clone();
    let agent = config.agent.clone();
    let model_provider = config.model_provider.clone();
    let model_id = config.model_id.clone();

    thread::spawn(move || {
        let state = state_clone;
        let voice_events = voice_events.clone();
        let mut partial = String::new();
        // Todo encerramento de turno (sucesso, erro, cancel ou timeout) deve
        // notificar tanto a UI quanto a conexão `ai.ctl` (`voice_events`), para
        // que o chamador nunca fique esperando um `done` que não chega.
        let finish = |content: String, error: Option<String>| {
            let _ = tx.send((
                run_id,
                StreamEvent::Done {
                    content: content.clone(),
                    error: error.clone(),
                },
            ));
            if let Some(events) = voice_events.as_ref() {
                let _ = events.send(VoiceEvent::Done {
                    run_id,
                    content,
                    error,
                });
            }
        };
        let result = (|| -> Result<()> {
            client.ensure_connected()?;

            let store = GatewaySessionStore::new();
            let model = if !model_provider.is_empty() && !model_id.is_empty() {
                Some(ModelRef {
                    provider_id: model_provider,
                    model_id,
                })
            } else {
                None
            };
            // Valida/retoma a sessão de conversa e envia a mensagem, recriando
            // a sessão se o gateway tiver descartado o ID salvo localmente.
            let session_id = ensure_gateway_session(
                &client,
                &state,
                &store,
                &session_title,
                &agent,
                model.clone(),
            )?;
            let (session_id, outcome) = send_with_session_recovery(
                &client,
                &session_id,
                &state,
                &store,
                &session_title,
                &agent,
                model,
                &text,
            )?;
            match outcome {
                SendOutcome::Sent => {}
                SendOutcome::FastReply(reply_text) => {
                    let _ = tx.send((run_id, StreamEvent::Delta(reply_text.clone())));
                    finish(reply_text, None);
                    return Ok(());
                }
            }

            // Confirmação pendente no chat: a decisão da UI é coletada sem
            // bloquear a leitura de eventos do gateway (outro cliente pode
            // resolver a permissão e o turno pode terminar antes da UI decidir).
            let mut pending_permission: Option<(String, mpsc::Receiver<PermissionReply>, Instant)> =
                None;
            let reject_pending_permission =
                |pending: &mut Option<(String, mpsc::Receiver<PermissionReply>, Instant)>,
                 client: &GatewayClient,
                 session_id: &str| {
                    if let Some((request_id, _, _)) = pending.take() {
                        let _ = client.respond_permission(
                            session_id,
                            &request_id,
                            PermissionReply::Reject,
                        );
                    }
                };

            // Loop de eventos do gateway. Turnos com ferramentas longas podem
            // ficar sem eventos por mais de 30s; o timeout também cobre a
            // perda silenciosa da conexão.
            loop {
                if cancel.load(Ordering::Relaxed) {
                    reject_pending_permission(&mut pending_permission, &client, &session_id);
                    finish(partial.clone(), Some("cancelled".into()));
                    return Ok(());
                }
                // Verifica se a UI decidiu a confirmação sem parar o loop.
                match pending_permission.as_ref() {
                    Some((request_id, reply_rx, deadline)) => match reply_rx.try_recv() {
                        Ok(decision) => {
                            let _ = client.respond_permission(&session_id, request_id, decision);
                            pending_permission = None;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => pending_permission = None,
                        Err(mpsc::TryRecvError::Empty) if Instant::now() >= *deadline => {
                            let _ = client.respond_permission(
                                &session_id,
                                request_id,
                                PermissionReply::Reject,
                            );
                            pending_permission = None;
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                    },
                    None => {}
                }
                let wait = if pending_permission.is_some() {
                    Duration::from_millis(100)
                } else {
                    Duration::from_secs(180)
                };
                let notification = match events_rx.lock().unwrap().recv_timeout(wait) {
                    Ok(n) => n,
                    Err(mpsc::RecvTimeoutError::Timeout) if pending_permission.is_some() => {
                        if cancel.load(Ordering::Relaxed) {
                            reject_pending_permission(
                                &mut pending_permission,
                                &client,
                                &session_id,
                            );
                            finish(partial.clone(), Some("cancelled".into()));
                            return Ok(());
                        }
                        continue;
                    }
                    Err(_) => {
                        reject_pending_permission(&mut pending_permission, &client, &session_id);
                        // Tenta extrair o erro de conexão capturado pelo cliente WS
                        let conn_error = client
                            .conn_error()
                            .unwrap_or_else(|| "conexão com o gateway foi encerrada inesperadamente".into());
                        finish(
                            partial.clone(),
                            Some(format!("erro de conexão com o gateway: {conn_error}")),
                        );
                        return Ok(());
                    }
                };
                let origin = if is_voice {
                    Origin::Voice
                } else {
                    Origin::Chat
                };
                let action = translate(&notification, run_id, origin, &mut partial);
                match action {
                    TurnAction::Delta(delta) => {
                        let _ = tx.send((run_id, StreamEvent::Delta(delta.clone())));
                        if let Some(events) = voice_events.as_ref() {
                            let _ = events.send(VoiceEvent::Delta {
                                run_id,
                                text: delta.clone(),
                            });
                        }
                    }
                    TurnAction::Permission {
                        asked,
                        reply: Some(PermissionReply::Reject),
                        voice_notice,
                    } => {
                        // Falha segura: não aprovamos automaticamente.
                        let _ = client.respond_permission(
                            &session_id,
                            &asked.request_id,
                            PermissionReply::Reject,
                        );
                        if let Some(event) = voice_notice
                            && let Some(events) = voice_events.as_ref()
                        {
                            let _ = events.send(event);
                        }
                    }
                    TurnAction::Permission {
                        asked, reply: None, ..
                    } => {
                        // Chat: aguarda confirmação explícita da UI sem bloquear
                        // os demais eventos do turno (fail-closed se expirar).
                        let (reply_tx, reply_rx) = mpsc::channel();
                        let _ = tx.send((
                            run_id,
                            StreamEvent::PermissionAsked {
                                asked: asked.clone(),
                                reply_tx,
                            },
                        ));
                        pending_permission = Some((
                            asked.request_id.clone(),
                            reply_rx,
                            Instant::now() + Duration::from_secs(120),
                        ));
                    }
                    TurnAction::Done { content, error } => {
                        reject_pending_permission(&mut pending_permission, &client, &session_id);
                        finish(content, error);
                        return Ok(());
                    }
                    TurnAction::None => {}
                    TurnAction::Permission {
                        asked: _,
                        reply: Some(PermissionReply::Once | PermissionReply::Always),
                        ..
                    } => {
                        // A UI define a decisão; não deve chegar aqui com `Some`
                        // vindo do tradutor para chat (só voz tem `Some(Reject)`).
                    }
                }
            }
        })();

        match result {
            Ok(()) => {}
            Err(error) => finish(partial, Some(error.to_string())),
        }

        if is_voice {
            let _ = streaming_voice_done(&state, &tx, run_id);
        }
    });

    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        let shared = state.lock().unwrap();
        refresh_ui(&prompt, &history, &shared);
    }
}

/// Após um turno de voz, envia `Done` no canal `ai.ctl` se ainda não enviado.
fn streaming_voice_done(
    state: &Shared,
    tx: &mpsc::Sender<(u64, StreamEvent)>,
    run_id: u64,
) -> Result<()> {
    let shared = state.lock().unwrap();
    if shared.streaming.load(Ordering::Relaxed) {
        drop(shared);
        let _ = tx.send((
            run_id,
            StreamEvent::Done {
                content: String::new(),
                error: None,
            },
        ));
    }
    Ok(())
}

fn cancel(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak) {
    let mut shared = state.lock().unwrap();
    if !shared.streaming.load(Ordering::Relaxed) {
        return;
    }
    shared.cancel.store(true, Ordering::Relaxed);
    // Invalida eventos tardios da execução cancelada.
    shared.run_id += 1;
    shared.confirm_responder = None;
    shared.confirm_text.clear();
    if let Some(responder) = shared.question_responder.take() {
        let _ = responder.send(None);
    }
    shared.question_text.clear();
    shared.question_options.clear();
    shared.question_free_text = true;
    shared.streaming.store(false, Ordering::Relaxed);
    shared.partial.clear();
    // Responder Reject ao gateway para permissão pendente, se houver,
    // para não deixar o turno esperando confirmação.
    let client = shared.gateway_client.clone();
    let session_id = shared.pending_permission_session_id.take();
    let request_id = shared.pending_permission_request_id.take();
    drop(shared);
    if let (Some(session_id), Some(request_id)) = (session_id, request_id) {
        let _ = client.respond_permission(&session_id, &request_id, PermissionReply::Reject);
    }
    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        let shared = state.lock().unwrap();
        refresh_ui(&prompt, &history, &shared);
    }
}

fn new_session(
    state: &Shared,
    prompt: &PromptWeak,
    history: &HistoryWeak,
    store: &GatewaySessionStore,
) {
    let mut shared = state.lock().unwrap();
    shared.cancel.store(true, Ordering::Relaxed);
    shared.run_id += 1;
    shared.transcript.clear();
    shared.confirm_responder = None;
    shared.confirm_text.clear();
    shared.question_responder = None;
    shared.question_text.clear();
    shared.question_options.clear();
    shared.question_free_text = true;
    shared.partial.clear();
    shared.session_id = None;
    shared.streaming.store(false, Ordering::Relaxed);
    let _ = store.clear();
    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        prompt.set_busy(false);
        history.set_busy(false);
        refresh_ui(&prompt, &history, &shared);
    }
}

fn respond_confirm(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak, allow: bool) {
    let decision = if allow {
        PermissionReply::Once
    } else {
        PermissionReply::Reject
    };
    let mut shared = state.lock().unwrap();
    if let Some(responder) = shared.confirm_responder.take() {
        let _ = responder.send(decision);
    }
    shared.confirm_text.clear();
    shared.pending_permission_session_id = None;
    shared.pending_permission_request_id = None;
    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        refresh_ui(&prompt, &history, &shared);
    }
}

fn answer_question(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak, answer: String) {
    let mut shared = state.lock().unwrap();
    if let Some(responder) = shared.question_responder.take() {
        let _ = responder.send(Some(answer));
    }
    shared.question_text.clear();
    shared.question_options.clear();
    shared.question_free_text = true;
    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        refresh_ui(&prompt, &history, &shared);
    }
}

fn refresh_ui(prompt: &AiPromptWindow, history: &AiHistoryWindow, shared: &SharedState) {
    let messages: Vec<UiMessage> = shared.transcript.iter().cloned().collect();
    let widths = history_width_px();
    let mut offsets: Vec<i32> = Vec::new();
    let mut heights: Vec<i32> = Vec::new();
    let mut y = 0i32;
    for msg in &messages {
        let h = estimate_message_height(msg, widths);
        offsets.push(y);
        heights.push(h);
        y += h + 6; // gap entre mensagens
    }
    history.set_message_offsets(ModelRc::new(VecModel::from(offsets)));
    history.set_message_heights(ModelRc::new(VecModel::from(heights)));
    history.set_messages_height((y as f32).into());

    history.set_messages(ModelRc::new(VecModel::from(messages)));
    history.set_session_id(
        shared
            .session_id
            .as_deref()
            .unwrap_or("")
            .to_string()
            .into(),
    );
    history.set_confirming(shared.confirm_responder.is_some());
    history.set_confirm_text(shared.confirm_text.clone().into());
    history.set_asking(shared.question_responder.is_some());
    history.set_question_text(shared.question_text.clone().into());
    let options: Vec<slint::SharedString> = shared
        .question_options
        .iter()
        .map(|option| option.as_str().into())
        .collect();
    history.set_question_options(ModelRc::new(VecModel::from(options)));
    let tools: Vec<UiTool> = Vec::new(); // tools MCP pertencem ao gateway/opencode
    history.set_tools(ModelRc::new(VecModel::from(tools)));

    let busy = shared.streaming.load(Ordering::Relaxed);
    prompt.set_busy(busy);
    history.set_busy(busy);

    // Status discreto na barra do prompt.
    let status = if shared.confirm_responder.is_some() {
        "aguardando confirmação no chat".into()
    } else if shared.question_responder.is_some() {
        "pergunta do agente — responda no prompt".into()
    } else if busy {
        "processando…".into()
    } else {
        "".into()
    };
    prompt.set_status_text(status);
    history.set_config_open(shared.config_open);
    history.set_active_tab(shared.active_tab.clone().into());
}

/// Largura útil estimada (px) para o texto de cada mensagem na história
/// (sidebar menos padding/margem). Usada para calcular quebras de linha.
fn history_width_px() -> f64 {
    220.0
}

/// Estima a altura (px) de uma mensagem em texto corrido: 1 linha do rótulo
/// (quando relevante) + N linhas de conteúdo, com ~18px de altura de linha.
fn estimate_message_height(msg: &UiMessage, width_px: f64) -> i32 {
    const LINE_HEIGHT: f64 = 18.0;
    const PADDING_V: f64 = 8.0;
    const CHAR_WIDTH: f64 = 7.0; // ~meio do font-size de 13px

    let content_width = width_px.max(80.0);
    let mut lines = 0i32;
    for line in msg.content.split('\n') {
        if line.is_empty() {
            lines += 1;
            continue;
        }
        let chars = line.chars().count() as f64;
        let per_line = (content_width / CHAR_WIDTH).max(1.0) as i32;
        lines += 1 + (chars as i32 / per_line).max(0);
    }
    let height = (lines as f64 * LINE_HEIGHT + PADDING_V).ceil() as i32;
    height.max(24)
}

fn truncate_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn apply_theme(prompt: &AiPromptWindow, history: &AiHistoryWindow) {
    let resolved = beca_core::config::load();
    let tokens = beca_ui::theme::ThemeTokens::from_voice_theme(&resolved.theme.voice_theme());
    tokens.apply_typed(&beca_ui::Theme::get(prompt));
    tokens.apply_typed(&beca_ui::Theme::get(history));
}

struct FocusedMonitor {
    name: String,
    width: u32,
    height: u32,
}

fn focused_monitor() -> Option<FocusedMonitor> {
    let output = std::process::Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()?;
    let monitors: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).ok()?;
    let monitor = monitors
        .into_iter()
        .find(|monitor| monitor.get("focused").and_then(|value| value.as_bool()) == Some(true))?;
    let name = monitor.get("name")?.as_str()?.to_string();
    let width = monitor
        .get("width")
        .and_then(|value| value.as_u64())
        .unwrap_or(1920) as u32;
    let height = monitor
        .get("height")
        .and_then(|value| value.as_u64())
        .unwrap_or(1080) as u32;
    Some(FocusedMonitor {
        name,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::is_session_not_found;

    #[test]
    fn detects_missing_session_errors() {
        assert!(is_session_not_found(
            "gateway error POST_FAILED: post message failed: 404 {\"_tag\":\"SessionNotFoundError\",\"sessionID\":\"ses_x\"}"
        ));
        assert!(is_session_not_found("session not found: ses_x"));
        assert!(is_session_not_found("unknown session"));
        assert!(!is_session_not_found("gateway connection lost"));
        assert!(!is_session_not_found("permission denied"));
    }
}

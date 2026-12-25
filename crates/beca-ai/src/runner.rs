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

use crate::agent::{
    Agent, AgentEvent, LoopLimits, Message as AgentMessage, ToolRegistry, backend_from_config,
    limits_from_config, registry_from_config, system_prompt_for_input,
};
use crate::server::{ControlEvent, VoiceEvent};
use crate::session::{AiMessage, AiRole, AiSession, AiStorage, MessageOrigin};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputOrigin {
    Text,
    Voice,
}

impl InputOrigin {
    fn is_voice(self) -> bool {
        matches!(self, Self::Voice)
    }

    fn message_origin(self) -> MessageOrigin {
        match self {
            Self::Text => MessageOrigin::Text,
            Self::Voice => MessageOrigin::Voice,
        }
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

struct SharedState {
    session: AiSession,
    storage: AiStorage,
    config: AiModuleConfig,
    registry: Arc<ToolRegistry>,
    limits: LoopLimits,
    max_messages: usize,
    cancel: Arc<AtomicBool>,
    streaming: Arc<AtomicBool>,
    /// Identificador da execução atual; eventos de execuções antigas são
    /// ignorados (ex.: após cancelar).
    run_id: u64,
    /// Canal para responder a um pedido de confirmação de ferramenta.
    confirm_responder: Option<mpsc::Sender<bool>>,
    confirm_text: String,
    /// Canal e texto de uma pergunta (`question`) aguardando resposta.
    question_responder: Option<mpsc::Sender<Option<String>>>,
    question_text: String,
    question_options: Vec<String>,
    question_free_text: bool,
    /// Entradas transitórias de ferramentas durante a execução atual.
    live_tools: Vec<AiMessage>,
    tx: mpsc::Sender<(u64, StreamEvent)>,
}

type Shared = Arc<Mutex<SharedState>>;

enum StreamEvent {
    Delta(String),
    ToolStarted {
        name: String,
        arguments: String,
    },
    ToolFinished {
        name: String,
        output: String,
        is_error: bool,
    },
    ConfirmRequest {
        name: String,
        arguments: String,
        reason: String,
        responder: mpsc::Sender<bool>,
    },
    QuestionRequest {
        question: String,
        options: Vec<String>,
        free_text: bool,
        responder: mpsc::Sender<Option<String>>,
    },
    Done {
        messages: Vec<AgentMessage>,
        partial: String,
        error: Option<String>,
    },
}

type PromptWeak = Weak<AiPromptWindow>;
type HistoryWeak = Weak<AiHistoryWindow>;

const UI_TOOL_PREVIEW_BYTES: usize = 400;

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

    let storage = AiStorage::new();
    let session = storage.load_or_new();
    let (tx, rx) = mpsc::channel::<(u64, StreamEvent)>();
    let registry = Arc::new(registry_from_config(&cfg));
    let limits = limits_from_config(&cfg);
    let max_messages = cfg.max_messages;
    let state: Shared = Arc::new(Mutex::new(SharedState {
        session,
        storage,
        config: cfg.clone(),
        registry,
        limits,
        max_messages,
        cancel: Arc::new(AtomicBool::new(false)),
        streaming: Arc::new(AtomicBool::new(false)),
        run_id: 0,
        confirm_responder: None,
        confirm_text: String::new(),
        question_responder: None,
        question_text: String::new(),
        question_options: Vec::new(),
        question_free_text: true,
        live_tools: Vec::new(),
        tx,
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
            new_session(&state, &prompt_weak, &history_weak);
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
        history.on_tool_toggled(move |name, enabled| {
            let name = name.to_string();
            {
                let mut shared = state.lock().unwrap();
                let result = shared
                    .registry
                    .set_tool_enabled(&name, enabled)
                    .and_then(|_| beca_core::config::set_ai_tool_enabled(&name, enabled));
                match result {
                    Ok(()) => {
                        shared.config.tools.disabled_tools = shared.registry.disabled_tools();
                    }
                    Err(error) => {
                        eprintln!("[ai] failed to toggle tool {name}: {error}");
                        let _ = shared.registry.set_tool_enabled(&name, !enabled);
                    }
                }
            }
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
            // Verifica watchdog: streaming travado por muito tempo?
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
                        shared.session.end_streaming_assistant();
                        shared.live_tools.clear();
                        if let Err(error) = shared.storage.save(&shared.session) {
                            eprintln!("[ai] save failed: {error:#}");
                        }
                    }
                }
                if let (Some(prompt), Some(history)) =
                    (ui_prompt.upgrade(), ui_history.upgrade())
                {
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
                        // Atualiza watchdog enquanto houver atividade.
                        if shared.streaming.load(Ordering::Relaxed) {
                            *streaming_since_for_ui.lock().unwrap() = Some(Instant::now());
                        }
                        match event {
                            StreamEvent::Delta(content) => {
                                shared.session.update_streaming_assistant(content);
                            }
                            StreamEvent::ToolStarted { name, arguments } => {
                                shared.session.end_streaming_assistant();
                                let args = truncate_text(&arguments, UI_TOOL_PREVIEW_BYTES);
                                let mut entry = AiMessage::tool(
                                    String::new(),
                                    name,
                                    format!("({args})"),
                                    false,
                                );
                                entry.streaming = true;
                                shared.live_tools.push(entry);
                            }
                            StreamEvent::ToolFinished {
                                name,
                                output,
                                is_error,
                            } => {
                                let preview = truncate_text(&output, UI_TOOL_PREVIEW_BYTES);
                                if let Some(entry) = shared
                                    .live_tools
                                    .iter_mut()
                                    .rev()
                                    .find(|entry| entry.tool_name == name && entry.streaming)
                                {
                                    entry.content.push_str(&format!("\n→ {preview}"));
                                    entry.streaming = false;
                                    entry.is_error = is_error;
                                } else {
                                    let mut entry =
                                        AiMessage::tool(String::new(), name, preview, is_error);
                                    entry.streaming = false;
                                    shared.live_tools.push(entry);
                                }
                            }
                            StreamEvent::ConfirmRequest {
                                name,
                                arguments,
                                reason,
                                responder,
                            } => {
                                let args = truncate_text(&arguments, 160);
                                shared.confirm_text = truncate_text(
                                    &format!(
                                        "{name}({args})\n{reason}\nUse Permitir/Negar ou digite sim/neg no prompt."
                                    ),
                                    320,
                                );
                                shared.confirm_responder = Some(responder);
                            }
                            StreamEvent::QuestionRequest {
                                question,
                                options,
                                free_text,
                                responder,
                            } => {
                                shared.question_text = truncate_text(&question, 360);
                                shared.question_options = options
                                    .into_iter()
                                    .take(8)
                                    .map(|option| truncate_text(&option, 80))
                                    .collect();
                                shared.question_free_text = free_text;
                                shared.question_responder = Some(responder);
                            }
                            StreamEvent::Done {
                                messages,
                                partial,
                                error,
                            } => {
                                shared.confirm_responder = None;
                                shared.confirm_text.clear();
                                shared.question_responder = None;
                                shared.question_text.clear();
                                shared.question_options.clear();
                                shared.question_free_text = true;
                                shared.streaming.store(false, Ordering::Relaxed);
                                *streaming_since_for_ui.lock().unwrap() = None;
                                if let Some(error) = error {
                                    eprintln!("[ai] {error}");
                                }
                                let max_messages = shared.max_messages;
                                if !messages.is_empty() {
                                    shared
                                        .session
                                        .replace_from_agent_messages(&messages, max_messages);
                                }
                                if !partial.trim().is_empty() {
                                    let already =
                                        shared.session.messages.last().is_some_and(|message| {
                                            message.role == AiRole::Assistant
                                                && message.content.contains(partial.trim())
                                        });
                                    if !already {
                                        shared.session.push(
                                            AiMessage::assistant(partial, false),
                                            max_messages,
                                        );
                                    }
                                }
                                shared.live_tools.clear();
                                shared.session.end_streaming_assistant();
                                if let Err(error) = shared.storage.save(&shared.session) {
                                    eprintln!("[ai] save failed: {error:#}");
                                }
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
                        new_session(&state, &prompt_weak, &history_weak);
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
    let (run_id, messages, config, registry, limits, cancel, tx) = {
        let mut shared = state.lock().unwrap();
        if shared.streaming.load(Ordering::Relaxed) {
            send_voice_done(
                voice_events.as_ref(),
                String::new(),
                Some("assistente ocupado".into()),
            );
            return;
        }
        let max_messages = shared.max_messages;
        shared.live_tools.clear();
        shared.session.push(
            AiMessage::user_with_origin(text, origin.message_origin()),
            max_messages,
        );
        if let Err(error) = shared.storage.save(&shared.session) {
            eprintln!("[ai] save failed: {error:#}");
        }
        shared.cancel.store(false, Ordering::Relaxed);
        shared.streaming.store(true, Ordering::Relaxed);
        shared.run_id += 1;
        let run_id = shared.run_id;
        let system_prompt = system_prompt_for_input(&shared.config, origin.is_voice());
        (
            run_id,
            shared.session.api_messages(&system_prompt, max_messages),
            shared.config.clone(),
            shared.registry.clone(),
            shared.limits,
            shared.cancel.clone(),
            shared.tx.clone(),
        )
    };

    let is_voice = origin.is_voice();
    thread::spawn(move || {
        let backend = backend_from_config(&config);
        let agent = Agent {
            backend: &backend,
            registry: registry.as_ref(),
            model: config.model.clone(),
            limits,
        };
        let mut messages = messages;
        let mut partial = String::new();
        let voice_blocked = std::cell::RefCell::<Option<String>>::new(None);
        let mut on_event = |event: AgentEvent| match event {
            AgentEvent::Delta(delta) => {
                partial.push_str(&delta);
                let _ = tx.send((run_id, StreamEvent::Delta(partial.clone())));
                if let Some(events) = &voice_events
                    && !cancel.load(Ordering::Relaxed)
                {
                    let _ = events.send(VoiceEvent::Delta {
                        run_id,
                        text: delta.to_string(),
                    });
                }
            }
            AgentEvent::ToolStarted { name, arguments } => {
                partial.clear();
                let _ = tx.send((run_id, StreamEvent::ToolStarted { name, arguments }));
            }
            AgentEvent::ToolFinished {
                name,
                output,
                is_error,
            } => {
                let _ = tx.send((
                    run_id,
                    StreamEvent::ToolFinished {
                        name,
                        output,
                        is_error,
                    },
                ));
            }
            AgentEvent::ToolNeedsConfirmation { .. } => {}
        };
        let mut approver = |name: &str, arguments: &str, reason: &str| -> bool {
            if is_voice {
                // Voz não tem UI de Permitir/Negar: nunca auto-aprovar `Ask`.
                let args = truncate_text(arguments, 160);
                let text =
                    truncate_text(&format!("{name}({args})\n{reason}\nConfirme no chat."), 320);
                voice_blocked
                    .borrow_mut()
                    .get_or_insert_with(|| "precisa de confirmação no chat".to_string());
                if let Some(events) = &voice_events {
                    let _ = events.send(VoiceEvent::Confirm { run_id, text });
                }
                return false;
            }
            let (responder, response) = mpsc::channel::<bool>();
            if tx
                .send((
                    run_id,
                    StreamEvent::ConfirmRequest {
                        name: name.to_string(),
                        arguments: arguments.to_string(),
                        reason: reason.to_string(),
                        responder,
                    },
                ))
                .is_err()
            {
                return false;
            }
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                match response.recv_timeout(Duration::from_millis(100)) {
                    Ok(answer) => return answer,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return false,
                }
            }
        };
        let result = {
            let question_timeout =
                Duration::from_secs(if config.tools.question_timeout_secs == 0 {
                    120
                } else {
                    config.tools.question_timeout_secs.clamp(1, 3600)
                });
            let mut asker =
                |question: &str, options: &[String], free_text: bool| -> Option<String> {
                    if is_voice {
                        let text = truncate_text(&format!("{question}\nResponda no chat."), 360);
                        voice_blocked
                            .borrow_mut()
                            .get_or_insert_with(|| "precisa responder no chat".to_string());
                        if let Some(events) = &voice_events {
                            let _ = events.send(VoiceEvent::Question { run_id, text });
                        }
                        return None;
                    }
                    let (responder, response) = mpsc::channel::<Option<String>>();
                    if tx
                        .send((
                            run_id,
                            StreamEvent::QuestionRequest {
                                question: question.to_string(),
                                options: options.to_vec(),
                                free_text,
                                responder,
                            },
                        ))
                        .is_err()
                    {
                        return None;
                    }
                    let started = std::time::Instant::now();
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            return None;
                        }
                        let elapsed = started.elapsed();
                        if elapsed >= question_timeout {
                            return None;
                        }
                        let step = (question_timeout - elapsed).min(Duration::from_millis(100));
                        match response.recv_timeout(step) {
                            Ok(answer) => return answer,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                        }
                    }
                };
            agent.run_with_callbacks(
                &mut messages,
                &cancel,
                &mut on_event,
                &mut approver,
                &mut asker,
                0,
            )
        };
        let mut error = match result {
            Ok(_) => None,
            Err(error) if error == "cancelled" => None,
            Err(error) => Some(error),
        };
        let content = if !partial.trim().is_empty() {
            partial.clone()
        } else {
            messages
                .iter()
                .rev()
                .find(|message| {
                    matches!(message, AgentMessage::Assistant { .. })
                        && !message.content().trim().is_empty()
                })
                .map(|message| message.content().to_string())
                .unwrap_or_default()
        };
        if error.is_none() && content.trim().is_empty() {
            error = voice_blocked.borrow().clone();
        }
        let _ = tx.send((
            run_id,
            StreamEvent::Done {
                messages,
                partial,
                error: error.clone(),
            },
        ));
        if let Some(events) = &voice_events
            && !cancel.load(Ordering::Relaxed)
        {
            let _ = events.send(VoiceEvent::Done {
                run_id,
                content,
                error,
            });
        }
    });

    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        let shared = state.lock().unwrap();
        refresh_ui(&prompt, &history, &shared);
    }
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
    shared.session.end_streaming_assistant();
    shared.live_tools.clear();
    if let Err(error) = shared.storage.save(&shared.session) {
        eprintln!("[ai] save failed: {error:#}");
    }
    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        refresh_ui(&prompt, &history, &shared);
    }
}

fn new_session(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak) {
    let mut shared = state.lock().unwrap();
    shared.cancel.store(true, Ordering::Relaxed);
    shared.run_id += 1;
    if !shared.session.messages.is_empty()
        && let Err(error) = shared.storage.archive(&shared.session)
    {
        eprintln!("[ai] archive failed: {error:#}");
    }
    shared.session = AiSession::new();
    shared.confirm_responder = None;
    shared.confirm_text.clear();
    shared.question_responder = None;
    shared.question_text.clear();
    shared.question_options.clear();
    shared.question_free_text = true;
    shared.live_tools.clear();
    shared.streaming.store(false, Ordering::Relaxed);
    if let Err(error) = shared.storage.save(&shared.session) {
        eprintln!("[ai] save failed: {error:#}");
    }
    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        prompt.set_busy(false);
        history.set_busy(false);
        refresh_ui(&prompt, &history, &shared);
    }
}

fn respond_confirm(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak, allow: bool) {
    let mut shared = state.lock().unwrap();
    if let Some(responder) = shared.confirm_responder.take() {
        let _ = responder.send(allow);
    }
    shared.confirm_text.clear();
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
    let messages: Vec<UiMessage> = shared
        .session
        .messages
        .iter()
        .chain(shared.live_tools.iter())
        .filter_map(|message| {
            let (role, content) = match message.role {
                AiRole::User => ("user", message.content.clone()),
                AiRole::Assistant => {
                    if message.content.trim().is_empty() && !message.streaming {
                        return None;
                    }
                    ("assistant", message.content.clone())
                }
                AiRole::Tool => {
                    let label = if message.content.starts_with('(') {
                        format!("{}{}", message.tool_name, message.content)
                    } else if message.tool_name.is_empty() {
                        message.content.clone()
                    } else {
                        format!("{}: {}", message.tool_name, message.content)
                    };
                    ("tool", truncate_text(&label, UI_TOOL_PREVIEW_BYTES))
                }
            };
            Some(UiMessage {
                role: role.into(),
                content: content.into(),
                streaming: message.streaming,
            })
        })
        .collect();
    history.set_messages(ModelRc::new(VecModel::from(messages)));
    history.set_session_id(shared.session.id.clone().into());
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
    let tools: Vec<UiTool> = shared
        .registry
        .all_definitions()
        .into_iter()
        .map(|definition| {
            let enabled = shared.registry.tool_enabled(&definition.name);
            UiTool {
                name: definition.name.into(),
                description: truncate_text(&definition.description, 120).into(),
                enabled,
            }
        })
        .collect();
    history.set_tools(ModelRc::new(VecModel::from(tools)));
    let busy = shared.streaming.load(Ordering::Relaxed);
    prompt.set_busy(busy);
    history.set_busy(busy);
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

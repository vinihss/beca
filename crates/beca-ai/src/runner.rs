use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{ComponentHandle, Global, ModelRc, VecModel, Weak};

use beca_ui::AiMessage as UiMessage;
use beca_ui::{AiHistoryWindow, AiPromptWindow};

use crate::agent::{AgentConfig, stream_reply};
use crate::server::ControlEvent;
use crate::session::{AiMessage, AiRole, AiSession, AiStorage};

struct SharedState {
    session: AiSession,
    storage: AiStorage,
    config: AgentConfig,
    max_messages: usize,
    cancel: Arc<AtomicBool>,
    streaming: Arc<AtomicBool>,
    tx: mpsc::Sender<StreamEvent>,
}

type Shared = Arc<Mutex<SharedState>>;

#[derive(Debug)]
enum StreamEvent {
    Delta(String),
    Done { text: String, error: Option<String> },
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

    let storage = AiStorage::new();
    let session = storage.load_or_new();
    let (tx, rx) = mpsc::channel::<StreamEvent>();
    let state: Shared = Arc::new(Mutex::new(SharedState {
        session,
        storage,
        config: AgentConfig {
            url: cfg.url,
            model: cfg.model,
            system_prompt: cfg.system_prompt,
        },
        max_messages: cfg.max_messages,
        cancel: Arc::new(AtomicBool::new(false)),
        streaming: Arc::new(AtomicBool::new(false)),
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
        prompt.on_cancel_requested(move || cancel(&state));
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
        while !stop.load(Ordering::Relaxed) {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(event) => {
                    let state = ui_state.clone();
                    let prompt_weak = ui_prompt.clone();
                    let history_weak = ui_history.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let mut shared = state.lock().unwrap();
                        match event {
                            StreamEvent::Delta(content) => {
                                shared.session.update_streaming_assistant(content);
                            }
                            StreamEvent::Done { text, error } => {
                                shared.streaming.store(false, Ordering::Relaxed);
                                if let Some(error) = error {
                                    eprintln!("[ai] {error}");
                                }
                                let max_messages = shared.max_messages;
                                shared.session.finish_streaming(text, max_messages);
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
                    let _ = slint::invoke_from_event_loop(move || cancel(&state));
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
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    let (messages, config, cancel, tx) = {
        let mut shared = state.lock().unwrap();
        if shared.streaming.load(Ordering::Relaxed) {
            return;
        }
        let max_messages = shared.max_messages;
        shared.session.push(AiMessage::user(text), max_messages);
        if let Err(error) = shared.storage.save(&shared.session) {
            eprintln!("[ai] save failed: {error:#}");
        }
        shared.cancel.store(false, Ordering::Relaxed);
        shared.streaming.store(true, Ordering::Relaxed);
        (
            shared
                .session
                .api_messages(&shared.config.system_prompt, shared.max_messages),
            shared.config.clone(),
            shared.cancel.clone(),
            shared.tx.clone(),
        )
    };

    thread::spawn(move || {
        let mut answer = String::new();
        let result = stream_reply(&config, &messages, &cancel, &mut |delta| {
            answer.push_str(delta);
            let _ = tx.send(StreamEvent::Delta(answer.clone()));
        });
        let error = result.err().filter(|error| error != "cancelled");
        let _ = tx.send(StreamEvent::Done {
            text: answer,
            error,
        });
    });

    if let (Some(prompt), Some(history)) = (prompt.upgrade(), history.upgrade()) {
        let shared = state.lock().unwrap();
        refresh_ui(&prompt, &history, &shared);
    }
}

fn cancel(state: &Shared) {
    let shared = state.lock().unwrap();
    if !shared.streaming.load(Ordering::Relaxed) {
        return;
    }
    shared.cancel.store(true, Ordering::Relaxed);
    let _ = shared.tx.send(StreamEvent::Done {
        text: String::new(),
        error: None,
    });
}

fn new_session(state: &Shared, prompt: &PromptWeak, history: &HistoryWeak) {
    let mut shared = state.lock().unwrap();
    shared.cancel.store(true, Ordering::Relaxed);
    if !shared.session.messages.is_empty()
        && let Err(error) = shared.storage.archive(&shared.session)
    {
        eprintln!("[ai] archive failed: {error:#}");
    }
    shared.session = AiSession::new();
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

fn refresh_ui(prompt: &AiPromptWindow, history: &AiHistoryWindow, shared: &SharedState) {
    let messages: Vec<UiMessage> = shared
        .session
        .messages
        .iter()
        .map(|message| UiMessage {
            role: match message.role {
                AiRole::User => "user".into(),
                AiRole::Assistant => "assistant".into(),
            },
            content: message.content.clone().into(),
            streaming: message.streaming,
        })
        .collect();
    history.set_messages(ModelRc::new(VecModel::from(messages)));
    history.set_session_id(shared.session.id.clone().into());
    let busy = shared.streaming.load(Ordering::Relaxed);
    prompt.set_busy(busy);
    history.set_busy(busy);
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

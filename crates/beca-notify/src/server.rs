use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{ComponentHandle, Global, ModelRc, Timer, TimerMode, VecModel};

use beca_core::{
    NotificationItem, NotificationUrgency, NotificationsConfig, OsdConfig, OsdPayload,
};
use beca_ui::{NotificationStackWindow, NotifyActionUi, NotifyItemUi, OsdOverlayWindow};

use crate::state::{NotifyState, parse_actions, urgency_from_hints};

#[derive(Clone)]
struct Shared {
    notify: NotifyState,
    tx_ui: mpsc::Sender<UiEvent>,
    tx_dbus: mpsc::Sender<DbusOut>,
    notifications_cfg: NotificationsConfig,
    osd_cfg: OsdConfig,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum UiEvent {
    Show(NotificationItem),
    Replace(NotificationItem),
    Dismiss(u32),
    Clear,
    Osd(OsdPayload),
    #[allow(dead_code)]
    SetDnd(bool),
}

#[derive(Debug, Clone)]
enum DbusOut {
    Closed { id: u32, reason: u32 },
    ActionInvoked { id: u32, action_key: String },
}

pub fn serve() -> Result<()> {
    let resolved = beca_core::config::load();
    let notifications_cfg = resolved.config.notifications.clone();
    let osd_cfg = resolved.config.osd.clone();
    let notify_state = NotifyState::new(notifications_cfg.max_visible);

    let (tx_ui, rx_ui) = mpsc::channel::<UiEvent>();
    let (tx_dbus, rx_dbus) = mpsc::channel::<DbusOut>();
    let shared = Shared {
        notify: notify_state.clone(),
        tx_ui: tx_ui.clone(),
        tx_dbus: tx_dbus.clone(),
        notifications_cfg: notifications_cfg.clone(),
        osd_cfg: osd_cfg.clone(),
    };

    // control socket thread
    let ctl_path = crate::control_socket_path();
    if let Some(parent) = ctl_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let _ = std::fs::remove_file(&ctl_path);
    let listener = UnixListener::bind(&ctl_path)
        .with_context(|| format!("bind notify ctl socket {}", ctl_path.display()))?;
    {
        let shared = shared.clone();
        std::thread::spawn(move || control_loop(listener, shared));
    }

    // D-Bus thread (tokio + zbus)
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build();
            match rt {
                Ok(rt) => rt.block_on(async move {
                    if let Err(e) = run_dbus(shared, rx_dbus).await {
                        eprintln!("[notify] dbus server error: {e:#}");
                    }
                }),
                Err(e) => eprintln!("[notify] tokio runtime error: {e}"),
            }
        });
    }

    run_ui(notify_state, notifications_cfg, osd_cfg, rx_ui, tx_dbus)
}

fn control_loop(listener: UnixListener, shared: Shared) {
    for stream in listener.incoming().flatten() {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let _ = handle_control_client(stream, shared);
        });
    }
}

fn handle_control_client(stream: UnixStream, shared: Shared) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let trimmed = line.trim();
    let resp = if trimmed.starts_with('{') {
        match serde_json::from_str::<serde_json::Value>(trimmed) {
            Ok(v) => handle_control_json(v, &shared),
            Err(e) => serde_json::json!({"ok": false, "error": e.to_string()}),
        }
    } else {
        match trimmed {
            "clear" => {
                let ids: Vec<u32> = shared.notify.active().iter().map(|n| n.id).collect();
                shared.notify.clear();
                let _ = shared.tx_ui.send(UiEvent::Clear);
                for id in ids {
                    let _ = shared.tx_dbus.send(DbusOut::Closed { id, reason: 2 });
                }
                serde_json::json!({"ok": true})
            }
            "hide" => serde_json::json!({"ok": true}),
            "quit" => {
                let _ = writeln!(writer, "{}", serde_json::json!({"ok": true}));
                let _ = writer.flush();
                std::process::exit(0);
            }
            "status" => {
                serde_json::json!({"ok": true, "dnd": shared.notify.dnd(), "active": shared.notify.active().len()})
            }
            "history" => serde_json::json!({"ok": true, "items": shared.notify.history()}),
            _ => serde_json::json!({"ok": false, "error": "unknown command"}),
        }
    };
    let _ = writeln!(writer, "{}", resp);
    let _ = writer.flush();
    Ok(())
}

fn handle_control_json(v: serde_json::Value, shared: &Shared) -> serde_json::Value {
    let typ = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    match typ {
        "osd" => {
            if !shared.osd_cfg.enabled {
                return serde_json::json!({"ok": true, "ignored": "osd disabled"});
            }
            if let Ok(payload) =
                serde_json::from_value::<OsdPayload>(v.get("payload").cloned().unwrap_or_default())
            {
                let _ = shared.tx_ui.send(UiEvent::Osd(payload));
                serde_json::json!({"ok": true})
            } else {
                serde_json::json!({"ok": false, "error": "invalid osd payload"})
            }
        }
        "dnd" => {
            let mode = v.get("mode").and_then(|x| x.as_str()).unwrap_or("toggle");
            let enabled = shared.notify.set_dnd(mode);
            let _ = shared.tx_ui.send(UiEvent::SetDnd(enabled));
            serde_json::json!({"ok": true, "enabled": enabled})
        }
        "clear" => {
            let ids: Vec<u32> = shared.notify.active().iter().map(|n| n.id).collect();
            shared.notify.clear();
            let _ = shared.tx_ui.send(UiEvent::Clear);
            for id in ids {
                let _ = shared.tx_dbus.send(DbusOut::Closed { id, reason: 2 });
            }
            serde_json::json!({"ok": true})
        }
        "dismiss" => {
            let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            if shared.notify.dismiss(id).is_some() {
                let _ = shared.tx_ui.send(UiEvent::Dismiss(id));
                let _ = shared.tx_dbus.send(DbusOut::Closed { id, reason: 2 });
            }
            serde_json::json!({"ok": true})
        }
        "invoke" => {
            let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
            let action_id = v
                .get("action_id")
                .and_then(|x| x.as_str())
                .unwrap_or("default")
                .to_string();
            let _ = shared.tx_dbus.send(DbusOut::ActionInvoked {
                id,
                action_key: action_id,
            });
            if shared.notify.dismiss(id).is_some() {
                let _ = shared.tx_ui.send(UiEvent::Dismiss(id));
                let _ = shared.tx_dbus.send(DbusOut::Closed { id, reason: 2 });
            }
            serde_json::json!({"ok": true})
        }
        "show" | "replace" => {
            if !shared.notifications_cfg.enabled {
                return serde_json::json!({"ok": true, "ignored": "notifications disabled"});
            }
            if let Ok(item) = serde_json::from_value::<NotificationItem>(
                v.get("item").cloned().unwrap_or_default(),
            ) {
                let show = shared.notify.should_show_popup(item.urgency);
                if show {
                    let _ = shared.tx_ui.send(if typ == "replace" {
                        UiEvent::Replace(item.clone())
                    } else {
                        UiEvent::Show(item.clone())
                    });
                }
                serde_json::json!({"ok": true, "shown": show, "id": item.id})
            } else {
                serde_json::json!({"ok": false, "error": "invalid notification item"})
            }
        }
        "status" => {
            serde_json::json!({"ok": true, "dnd": shared.notify.dnd(), "active": shared.notify.active().len()})
        }
        "history" => serde_json::json!({"ok": true, "items": shared.notify.history()}),
        _ => serde_json::json!({"ok": false, "error": "unknown type"}),
    }
}

struct NotifyIface {
    shared: Shared,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl NotifyIface {
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, zbus::zvariant::Value<'_>>,
        expire_timeout: i32,
    ) -> u32 {
        let urgency = urgency_from_hints(&hints);
        let timeout = crate::state::expire_timeout(
            expire_timeout,
            urgency,
            self.shared.notifications_cfg.default_timeout_ms,
            self.shared.notifications_cfg.critical_timeout_ms,
        );
        let (item, replaced) = self.shared.notify.push_notification(
            app_name,
            replaces_id,
            app_icon,
            summary,
            body,
            parse_actions(actions),
            urgency,
            timeout,
        );
        if self.shared.notifications_cfg.enabled
            && self.shared.notify.should_show_popup(item.urgency)
        {
            let _ = self.shared.tx_ui.send(if replaced {
                UiEvent::Replace(item.clone())
            } else {
                UiEvent::Show(item.clone())
            });
        }
        // schedule auto-close
        if item.expire_timeout_ms > 0 {
            let notify = self.shared.notify.clone();
            let tx = self.shared.tx_ui.clone();
            let tx_dbus = self.shared.tx_dbus.clone();
            let id = item.id;
            let ms = item.expire_timeout_ms;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                if notify.dismiss(id).is_some() {
                    let _ = tx.send(UiEvent::Dismiss(id));
                    let _ = tx_dbus.send(DbusOut::Closed { id, reason: 1 });
                }
            });
        }
        item.id
    }

    async fn close_notification(&self, id: u32) {
        if self.shared.notify.dismiss(id).is_some() {
            let _ = self.shared.tx_ui.send(UiEvent::Dismiss(id));
            let _ = self.shared.tx_dbus.send(DbusOut::Closed { id, reason: 3 });
        }
    }

    async fn get_capabilities(&self) -> Vec<String> {
        vec![
            "body".into(),
            "body-markup".into(),
            "actions".into(),
            "icon-static".into(),
            "persistence".into(),
        ]
    }

    async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "beca".into(),
            "vinihss".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }
}

async fn run_dbus(shared: Shared, rx_dbus: mpsc::Receiver<DbusOut>) -> Result<()> {
    let iface = NotifyIface { shared };
    let conn = zbus::connection::Builder::session()?
        .name("org.freedesktop.Notifications")?
        .serve_at("/org/freedesktop/Notifications", iface)?
        .build()
        .await?;

    let conn2 = conn.clone();
    let handle = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        while let Ok(msg) = rx_dbus.recv() {
            let conn = conn2.clone();
            let fut = async move {
                match msg {
                    DbusOut::Closed { id, reason } => {
                        let _ = conn
                            .emit_signal(
                                None::<()>,
                                "/org/freedesktop/Notifications",
                                "org.freedesktop.Notifications",
                                "NotificationClosed",
                                &(id, reason),
                            )
                            .await;
                    }
                    DbusOut::ActionInvoked { id, action_key } => {
                        let _ = conn
                            .emit_signal(
                                None::<()>,
                                "/org/freedesktop/Notifications",
                                "org.freedesktop.Notifications",
                                "ActionInvoked",
                                &(id, action_key),
                            )
                            .await;
                    }
                }
            };
            handle.block_on(fut);
        }
    });

    std::future::pending::<()>().await;
    #[allow(unreachable_code)]
    Ok(())
}

fn run_ui(
    notify_state: NotifyState,
    notifications_cfg: NotificationsConfig,
    osd_cfg: OsdConfig,
    rx_ui: mpsc::Receiver<UiEvent>,
    tx_dbus: mpsc::Sender<DbusOut>,
) -> Result<()> {
    let queue = Rc::new(RefCell::new(VecDeque::<Rc<MinimalSoftwareWindow>>::new()));
    beca_layer_shell::install_platform(queue.clone());

    let osd_window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    queue.borrow_mut().push_back(osd_window.clone());
    let notify_window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    queue.borrow_mut().push_back(notify_window.clone());

    let osd = OsdOverlayWindow::new().context("OsdOverlayWindow")?;
    let stack = NotificationStackWindow::new().context("NotificationStackWindow")?;

    let resolved = beca_core::config::load();
    let tokens = beca_ui::theme::ThemeTokens::from_voice_theme(&resolved.theme.voice_theme());
    tokens.apply_typed(&beca_ui::Theme::get(&osd));
    tokens.apply_typed(&beca_ui::Theme::get(&stack));

    osd.set_osd_shown(false);
    stack.set_items(ModelRc::new(VecModel::from(Vec::<NotifyItemUi>::new())));
    stack.set_stack_width((notifications_cfg.width as f32).max(1.0));

    let notify_state_for_cb = notify_state.clone();
    let stack_weak = stack.as_weak();
    let tx_dbus_dismiss = tx_dbus.clone();
    stack.on_dismissed(move |id| {
        let id = id as u32;
        if notify_state_for_cb.dismiss(id).is_some() {
            let _ = tx_dbus_dismiss.send(DbusOut::Closed { id, reason: 2 });
        }
        if let Some(stack) = stack_weak.upgrade() {
            refresh_stack(&stack, &notify_state_for_cb);
        }
    });
    let stack_weak2 = stack.as_weak();
    let notify_state_for_action = notify_state.clone();
    let tx_dbus_action = tx_dbus.clone();
    stack.on_action_clicked(move |id, action_id| {
        let id = id as u32;
        let action_key = action_id.to_string();
        let _ = tx_dbus_action.send(DbusOut::ActionInvoked {
            id,
            action_key: action_key.clone(),
        });
        if notify_state_for_action.dismiss(id).is_some() {
            let _ = tx_dbus_action.send(DbusOut::Closed { id, reason: 2 });
        }
        if let Some(stack) = stack_weak2.upgrade() {
            refresh_stack(&stack, &notify_state_for_action);
        }
        eprintln!("[notify] action invoked id={} action={}", id, action_key);
    });

    let stack_weak = stack.as_weak();
    let osd_weak = osd.as_weak();
    let notify_state_timer = notify_state.clone();
    let osd_hide_timer = Rc::new(RefCell::new(None::<Timer>));
    let osd_hide_timer_cb = osd_hide_timer.clone();
    let osd_default_ms = osd_cfg.default_duration_ms as u64;

    let pump = Timer::default();
    pump.start(TimerMode::Repeated, Duration::from_millis(50), move || {
        while let Ok(ev) = rx_ui.try_recv() {
            match ev {
                UiEvent::Osd(payload) => {
                    if let Some(osd) = osd_weak.upgrade() {
                        let _ = osd.show();
                        osd.set_osd_kind(payload.kind.into());
                        osd.set_osd_icon(payload.icon.into());
                        osd.set_osd_label(payload.label.unwrap_or_default().into());
                        osd.set_osd_value(payload.value.unwrap_or(0.0));
                        osd.set_osd_muted(payload.muted);
                        osd.set_osd_shown(true);
                        let dur = if payload.duration_ms == 0 {
                            osd_default_ms as u32
                        } else {
                            payload.duration_ms
                        } as u64;
                        let osd_weak2 = osd_weak.clone();
                        let t = Timer::default();
                        t.start(
                            TimerMode::SingleShot,
                            Duration::from_millis(dur.max(100)),
                            move || {
                                if let Some(osd) = osd_weak2.upgrade() {
                                    osd.set_osd_shown(false);
                                    let _ = osd.hide();
                                }
                            },
                        );
                        *osd_hide_timer_cb.borrow_mut() = Some(t);
                    }
                }
                UiEvent::Show(_)
                | UiEvent::Replace(_)
                | UiEvent::Dismiss(_)
                | UiEvent::Clear
                | UiEvent::SetDnd(_) => {
                    if let Some(stack) = stack_weak.upgrade() {
                        refresh_stack(&stack, &notify_state_timer);
                    }
                }
            }
        }
    });

    // Keep windows/stack alive by showing stack when needed; initial hidden.
    let _ = osd.hide();
    let _ = stack.hide();
    refresh_stack(&stack, &notify_state);

    let osd_anchor = osd_anchor_from_str(&osd_cfg.anchor);
    let osd_margin_bottom = osd_cfg.margin_bottom;
    let (n_anchor, mt, mr, mb, ml) = anchor_from_str(&notifications_cfg.anchor, &notifications_cfg);

    beca_ui::host::set_custom_event_loop(move || {
        beca_layer_shell::run_overlay_surfaces(vec![
            (
                osd_window.clone(),
                beca_layer_shell::OverlaySurfaceOptions {
                    namespace: "beca-osd",
                    width: 340,
                    height: 72,
                    anchor: osd_anchor,
                    margin_top: 0,
                    margin_right: 0,
                    margin_bottom: osd_margin_bottom,
                    margin_left: 0,
                    exclusive_zone: 0,
                    click_through: true,
                },
            ),
            (
                notify_window.clone(),
                beca_layer_shell::OverlaySurfaceOptions {
                    namespace: "beca-notifications",
                    width: notifications_cfg.width.max(200),
                    height: 600,
                    anchor: n_anchor,
                    margin_top: mt,
                    margin_right: mr,
                    margin_bottom: mb,
                    margin_left: ml,
                    exclusive_zone: 0,
                    click_through: false,
                },
            ),
        ])
    });

    // drive slint event loop
    let _pump_keep = pump;
    // _osd_hide_timer_cb is cloned into closure; keep container alive
    let _osd_keep = osd_hide_timer;
    beca_ui::host::run_event_loop().map_err(|e| anyhow::anyhow!(e))
}

fn refresh_stack(stack: &NotificationStackWindow, state: &NotifyState) {
    let items: Vec<NotifyItemUi> = state.active().into_iter().map(to_ui_item).collect();
    let has = !items.is_empty();
    stack.set_items(ModelRc::new(VecModel::from(items)));
    if has {
        let _ = stack.show();
    } else {
        let _ = stack.hide();
    }
}

fn to_ui_item(item: NotificationItem) -> NotifyItemUi {
    let actions: Vec<NotifyActionUi> = item
        .actions
        .into_iter()
        .map(|a| NotifyActionUi {
            id: a.id.into(),
            label: a.label.into(),
        })
        .collect();
    NotifyItemUi {
        id: item.id as i32,
        app_name: item.app_name.into(),
        app_icon: item.app_icon.into(),
        summary: item.summary.into(),
        body: item.body.into(),
        urgency: match item.urgency {
            NotificationUrgency::Low => "low".into(),
            NotificationUrgency::Normal => "normal".into(),
            NotificationUrgency::Critical => "critical".into(),
        },
        actions: ModelRc::new(VecModel::from(actions)),
    }
}

fn osd_anchor_from_str(anchor: &str) -> beca_layer_shell::OverlayAnchor {
    match anchor {
        "top-center" => beca_layer_shell::OverlayAnchor::TopCenter,
        "top-right" => beca_layer_shell::OverlayAnchor::TopRight,
        "top-left" => beca_layer_shell::OverlayAnchor::TopLeft,
        "bottom-right" => beca_layer_shell::OverlayAnchor::BottomRight,
        "bottom-left" => beca_layer_shell::OverlayAnchor::BottomLeft,
        _ => beca_layer_shell::OverlayAnchor::BottomCenter,
    }
}

fn anchor_from_str(
    anchor: &str,
    cfg: &NotificationsConfig,
) -> (beca_layer_shell::OverlayAnchor, i32, i32, i32, i32) {
    match anchor {
        "top-left" => (
            beca_layer_shell::OverlayAnchor::TopLeft,
            cfg.margin_top,
            0,
            0,
            cfg.margin_left,
        ),
        "bottom-right" => (
            beca_layer_shell::OverlayAnchor::BottomRight,
            0,
            cfg.margin_right,
            cfg.margin_bottom,
            0,
        ),
        "bottom-left" => (
            beca_layer_shell::OverlayAnchor::BottomLeft,
            0,
            0,
            cfg.margin_bottom,
            cfg.margin_left,
        ),
        "top-center" => (
            beca_layer_shell::OverlayAnchor::TopCenter,
            cfg.margin_top,
            0,
            0,
            0,
        ),
        _ => (
            beca_layer_shell::OverlayAnchor::TopRight,
            cfg.margin_top,
            cfg.margin_right,
            0,
            0,
        ),
    }
}

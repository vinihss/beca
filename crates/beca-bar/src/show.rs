use super::*;
use crate::hyprland::{clear_reserved_for_position, dock_bar_hyprland, set_monitor_reserved};
use beca_core::BarProperties;
use beca_ui::{BarWindow, Theme, WorkspaceItem};
use beca_widgets::{
    WidgetAction, WidgetController, WidgetId, WidgetLayout, WidgetSink, WorkspacesInfo,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

struct TypedSink<'a> {
    app: &'a BarWindow,
}

impl WidgetSink for TypedSink<'_> {
    fn set_visible(&self, id: WidgetId, visible: bool) {
        match id {
            WidgetId::Launcher => self.app.set_show_launcher(visible),
            WidgetId::Clock => self.app.set_show_clock(visible),
            WidgetId::Conversation => self.app.set_show_conversation(visible),
            WidgetId::VolumeOut => self.app.set_show_volume_out(visible),
            WidgetId::VolumeIn => self.app.set_show_volume_in(visible),
            WidgetId::Network => self.app.set_show_network(visible),
            WidgetId::Alerts => self.app.set_show_alerts(visible),
            WidgetId::Bluetooth => self.app.set_show_bluetooth(visible),
            WidgetId::Cpu => self.app.set_show_cpu(visible),
            WidgetId::Memory => self.app.set_show_memory(visible),
            WidgetId::Disk => self.app.set_show_disk(visible),
            WidgetId::Workspaces => self.app.set_show_workspaces(visible),
            WidgetId::Package => self.app.set_show_package(visible),
        }
    }

    fn set_section(&self, id: WidgetId, section: &'static str) {
        match id {
            WidgetId::Launcher => self.app.set_launcher_section(section.into()),
            WidgetId::Clock => self.app.set_clock_section(section.into()),
            WidgetId::Conversation => self.app.set_conversation_section(section.into()),
            WidgetId::VolumeOut => self.app.set_volume_out_section(section.into()),
            WidgetId::VolumeIn => self.app.set_volume_in_section(section.into()),
            WidgetId::Network => self.app.set_network_section(section.into()),
            WidgetId::Alerts => self.app.set_alerts_section(section.into()),
            WidgetId::Bluetooth => self.app.set_bluetooth_section(section.into()),
            WidgetId::Cpu => self.app.set_cpu_section(section.into()),
            WidgetId::Memory => self.app.set_memory_section(section.into()),
            WidgetId::Disk => self.app.set_disk_section(section.into()),
            WidgetId::Workspaces => self.app.set_workspaces_section(section.into()),
            WidgetId::Package => self.app.set_package_section(section.into()),
        }
    }

    fn set_text(&self, id: WidgetId, text: &str) {
        match id {
            WidgetId::Clock => self.app.set_clock_text(text.into()),
            WidgetId::VolumeOut => self.app.set_volume_out_text(text.into()),
            WidgetId::VolumeIn => self.app.set_volume_in_text(text.into()),
            WidgetId::Network => self.app.set_network_text(text.into()),
            WidgetId::Alerts => self.app.set_alerts_text(text.into()),
            WidgetId::Bluetooth => self.app.set_bluetooth_text(text.into()),
            WidgetId::Cpu => self.app.set_cpu_text(text.into()),
            WidgetId::Memory => self.app.set_memory_text(text.into()),
            WidgetId::Disk => self.app.set_disk_text(text.into()),
            WidgetId::Package => self.app.set_package_text(text.into()),
            WidgetId::Workspaces | WidgetId::Launcher | WidgetId::Conversation => {}
        }
    }

    fn set_muted(&self, id: WidgetId, muted: bool) {
        match id {
            WidgetId::VolumeOut => self.app.set_volume_out_muted(muted),
            WidgetId::VolumeIn => self.app.set_volume_in_muted(muted),
            _ => {}
        }
    }

    fn set_active(&self, id: WidgetId, active: bool) {
        if id == WidgetId::Conversation {
            self.app.set_conversation_active(active);
        }
    }

    fn set_workspaces(&self, id: WidgetId, info: &WorkspacesInfo) {
        if id != WidgetId::Workspaces {
            return;
        }
        let items: Vec<WorkspaceItem> = info
            .items
            .iter()
            .map(|workspace| WorkspaceItem {
                id: workspace.id,
                name: workspace.name.clone().into(),
                label: workspace.label.clone().into(),
                active: workspace.active,
                focused: workspace.focused,
                occupied: workspace.occupied,
                special: workspace.special,
            })
            .collect();
        let current: Vec<WorkspaceItem> = self.app.get_workspaces_items().iter().collect();
        if current == items {
            return;
        }
        self.app
            .set_workspaces_items(ModelRc::new(VecModel::from(items)));
    }
}

fn apply_action(weak: slint::Weak<BarWindow>, controller: &WidgetController, action: WidgetAction) {
    if let Some(app) = weak.upgrade() {
        let sink = TypedSink { app: &app };
        if let Some(update) = controller.act(action) {
            update.apply(&sink);
        }
    }
}

fn bind_callbacks(app: &BarWindow, controller: WidgetController) {
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_launcher_clicked(move || {
            apply_action(weak.clone(), &controller, WidgetAction::Launcher);
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_alerts_clicked(move || {
            apply_action(weak.clone(), &controller, WidgetAction::Alerts);
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_conversation_clicked(move || {
            apply_action(weak.clone(), &controller, WidgetAction::ConversationToggle);
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_volume_out_scrolled(move |delta| {
            if delta == 0.0 {
                return;
            }
            apply_action(
                weak.clone(),
                &controller,
                WidgetAction::VolumeScroll {
                    id: WidgetId::VolumeOut,
                    up: delta > 0.0,
                },
            );
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_volume_in_scrolled(move |delta| {
            if delta == 0.0 {
                return;
            }
            apply_action(
                weak.clone(),
                &controller,
                WidgetAction::VolumeScroll {
                    id: WidgetId::VolumeIn,
                    up: delta > 0.0,
                },
            );
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_volume_out_clicked(move || {
            apply_action(
                weak.clone(),
                &controller,
                WidgetAction::VolumeMute {
                    id: WidgetId::VolumeOut,
                },
            );
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_volume_in_clicked(move || {
            apply_action(
                weak.clone(),
                &controller,
                WidgetAction::VolumeMute {
                    id: WidgetId::VolumeIn,
                },
            );
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_network_clicked(move || {
            apply_action(weak.clone(), &controller, WidgetAction::Network);
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_bluetooth_clicked(move || {
            apply_action(weak.clone(), &controller, WidgetAction::Bluetooth);
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_workspace_clicked(move |name| {
            apply_action(
                weak.clone(),
                &controller,
                WidgetAction::WorkspaceClick {
                    name: name.to_string(),
                },
            );
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_workspace_scrolled(move |delta| {
            if delta == 0.0 {
                return;
            }
            apply_action(
                weak.clone(),
                &controller,
                WidgetAction::WorkspaceScroll { up: delta > 0.0 },
            );
        });
    }
    {
        let weak = app.as_weak();
        let controller = controller.clone();
        app.on_package_clicked(move || {
            apply_action(weak.clone(), &controller, WidgetAction::PackageRefresh);
        });
    }
}

pub fn show(position: &str) -> Result<()> {
    let resolved = beca_core::config::load();
    let bar_cfg = resolved.config.bar_config_for(position);
    let widgets = &resolved.config.widget;
    let theme = &resolved.theme;
    if !bar_cfg.enabled {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let force_window = std::env::var_os("BECA_BAR_FORCE_WINDOW").is_some();
        if !force_window {
            let pos = match position {
                "bottom" => beca_layer_shell::BarPosition::Bottom,
                _ => beca_layer_shell::BarPosition::Top,
            };
            match beca_layer_shell::run_bar(pos, &bar_cfg, widgets, theme) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    eprintln!(
                        "[beca-bar] layer-shell unavailable, falling back to window mode: {e}"
                    );

                    if (e.contains("dispatch:")
                        || e.contains("roundtrip:")
                        || e.contains("flush:")
                        || e.contains("Backend error")
                        || e.contains("Connection reset"))
                        && let Ok(exe) = std::env::current_exe()
                    {
                        let status = Command::new(exe)
                            .env("BECA_NO_DAEMON", "1")
                            .env("BECA_BAR_FORCE_WINDOW", "1")
                            .args(["mod", "--local", &format!("bar:show-{}", position)])
                            .status();
                        match status {
                            Ok(s) if s.success() => return Ok(()),
                            Ok(s) => {
                                anyhow::bail!("bar window fallback process exited with status {s}")
                            }
                            Err(err) => {
                                anyhow::bail!("failed to spawn bar window fallback: {err}")
                            }
                        }
                    }
                }
            }
        }
    }

    let theme = resolved.theme.voice_theme();

    let app = BarWindow::new().map_err(|e| anyhow::anyhow!("create BarWindow: {e}"))?;
    let tokens = beca_ui::theme::ThemeTokens::from_voice_theme(&theme);
    tokens.apply_typed(&app.global::<Theme>());

    let props = BarProperties::from_config(&bar_cfg);
    let layout = WidgetLayout::from_lookup(|name| props.section(name));
    let controller = WidgetController::new(layout, widgets.clock.format.clone());

    {
        let sink = TypedSink { app: &app };
        controller.apply_layout(&sink);
        controller.sample_all(&sink);
    }

    app.set_position(position.into());
    app.set_launcher_label(widgets.launcher.label.clone().into());
    app.set_begin_align(bar_cfg.begin_align.clone().into());
    app.set_center_align(bar_cfg.center_align.clone().into());
    app.set_end_align(bar_cfg.end_align.clone().into());
    app.set_background_opacity(bar_cfg.background_opacity);
    app.set_show_border(bar_cfg.show_border);
    if let Some(color) = bar_cfg
        .background
        .as_ref()
        .and_then(|s| beca_ui::theme::parse_color(s))
    {
        app.set_bar_background(slint::Brush::SolidColor(color));
    }

    bind_callbacks(&app, controller.clone());

    let running = Arc::new(AtomicBool::new(true));
    for (interval, group) in controller.timer_specs() {
        let running_flag = running.clone();
        let controller = controller.clone();
        let weak = app.as_weak();
        thread::spawn(move || {
            while running_flag.load(Ordering::Relaxed) {
                if let Some(update) = controller.sample(group) {
                    let weak2 = weak.clone();
                    let _ = beca_ui::host::invoke_on_event_loop(move || {
                        if let Some(app) = weak2.upgrade() {
                            let sink = TypedSink { app: &app };
                            update.apply(&sink);
                        }
                    });
                }
                thread::sleep(interval);
            }
        });
    }

    let pos = position.to_string();
    let dock_h = bar_cfg.height;
    let exclusive = bar_cfg.exclusive;
    let dock_monitor: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let dock_monitor_set = dock_monitor.clone();
    thread::spawn(move || {
        let mon = dock_bar_hyprland(&pos, dock_h, exclusive);
        if let Ok(mut slot) = dock_monitor_set.lock() {
            *slot = mon;
        }
    });

    app.show()
        .map_err(|e| anyhow::anyhow!("show BarWindow: {e}"))?;
    beca_ui::host::run_event_loop().map_err(|e| anyhow::anyhow!(e))?;
    running.store(false, Ordering::Relaxed);

    if exclusive {
        if let Ok(slot) = dock_monitor.lock() {
            if let Some(mon) = slot.as_ref() {
                set_monitor_reserved(mon, position, dock_h.max(24.0) as i64, false);
            } else {
                clear_reserved_for_position(position);
            }
        } else {
            clear_reserved_for_position(position);
        }
    }
    Ok(())
}

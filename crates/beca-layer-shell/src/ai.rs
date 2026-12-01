use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, SharedString};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Modifiers, RepeatInfo},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use xkeysym::Keysym;

const KEYBOARD_NONE: KeyboardInteractivity = KeyboardInteractivity::None;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiSurfaceKind {
    Prompt,
    History,
}

#[derive(Debug, Clone)]
pub struct AiSurfaceOptions {
    pub prompt_height: u32,
    pub sidebar_width: u32,
    pub sidebar_height: u32,
    pub margin: u32,
    pub output_name: Option<String>,
}

struct AiInstance {
    kind: AiSurfaceKind,
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
}

struct AiState {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    compositor: CompositorState,
    layer_shell: LayerShell,
    qh: QueueHandle<Self>,

    prompt: Rc<MinimalSoftwareWindow>,
    history: Rc<MinimalSoftwareWindow>,
    prompt_height: u32,
    history_width: u32,
    history_height: u32,
    margin: u32,
    output_name: Option<String>,
    instances: Vec<AiInstance>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    focused_kind: Option<AiSurfaceKind>,
    exit: bool,
    quit: Arc<AtomicBool>,
    visible_flag: Arc<AtomicBool>,
}

impl AiState {
    fn visible(&self) -> bool {
        self.prompt.is_visible()
    }

    fn sync_visibility(&mut self) -> Result<(), String> {
        let visible = self.visible();
        if visible && self.instances.is_empty() {
            self.create_surfaces()?;
        } else if !visible && !self.instances.is_empty() {
            self.destroy_surfaces();
        }
        Ok(())
    }

    fn selected_output(&self) -> Option<wl_output::WlOutput> {
        let outputs: Vec<_> = self.output_state.outputs().collect();
        if let Some(name) = &self.output_name
            && let Some(out) = outputs.iter().find(|out| {
                self.output_state
                    .info(out)
                    .map(|info| info.name.as_deref() == Some(name.as_str()))
                    .unwrap_or(false)
            })
        {
            return Some(out.clone());
        }
        outputs.into_iter().next()
    }

    fn create_surfaces(&mut self) -> Result<(), String> {
        let output = self.selected_output();

        for (kind, window, layer_width, height, anchor) in [
            (
                AiSurfaceKind::Prompt,
                self.prompt.clone(),
                0,
                self.prompt_height,
                Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            ),
            (
                AiSurfaceKind::History,
                self.history.clone(),
                self.history_width,
                self.history_height,
                Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM,
            ),
        ] {
            let surface = self.compositor.create_surface(&self.qh);
            let layer = self.layer_shell.create_layer_surface(
                &self.qh,
                surface,
                Layer::Overlay,
                Some(match kind {
                    AiSurfaceKind::Prompt => "beca-ai-prompt",
                    AiSurfaceKind::History => "beca-ai-history",
                }),
                output.as_ref(),
            );
            let width = if layer_width == 0 { 900 } else { layer_width };
            layer.set_anchor(anchor);
            layer.set_size(layer_width, height);
            layer.set_margin(
                self.margin as i32,
                self.margin as i32,
                self.margin as i32,
                self.margin as i32,
            );
            layer.set_exclusive_zone(0);
            layer.set_keyboard_interactivity(match kind {
                AiSurfaceKind::Prompt => KeyboardInteractivity::Exclusive,
                AiSurfaceKind::History => KEYBOARD_NONE,
            });
            layer.commit();
            window.set_size(PhysicalSize::new(width, height));

            let pool = SlotPool::new((width * height * 4) as usize, &self.shm)
                .map_err(|error| format!("ai shm pool: {error}"))?;
            self.instances.push(AiInstance {
                kind,
                layer,
                pool,
                width,
                height,
                configured: false,
            });
        }
        Ok(())
    }

    fn destroy_surfaces(&mut self) {
        self.instances.clear();
        self.focused_kind = None;
    }

    fn instance_for_layer_mut(&mut self, layer: &LayerSurface) -> Option<&mut AiInstance> {
        self.instances.iter_mut().find(|i| &i.layer == layer)
    }

    fn instance_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<AiSurfaceKind> {
        self.instances
            .iter()
            .find(|i| i.layer.wl_surface() == surface)
            .map(|i| i.kind)
    }

    fn window_for(&self, kind: AiSurfaceKind) -> &Rc<MinimalSoftwareWindow> {
        match kind {
            AiSurfaceKind::Prompt => &self.prompt,
            AiSurfaceKind::History => &self.history,
        }
    }

    fn draw_all(&mut self) {
        for idx in 0..self.instances.len() {
            self.draw_one(idx);
        }
    }

    fn draw_one(&mut self, idx: usize) {
        let Some(instance) = self.instances.get(idx) else {
            return;
        };
        if !instance.configured {
            return;
        }
        let kind = instance.kind;
        let width = instance.width.max(1);
        let height = instance.height.max(1);
        let stride = width as i32 * 4;
        let qh = self.qh.clone();
        let window = self.window_for(kind).clone();
        let layer = instance.layer.clone();
        let pool = &mut self.instances[idx].pool;

        let rendered = window.draw_if_needed(|renderer| {
            let (buffer, canvas) = match pool.create_buffer(
                width as i32,
                height as i32,
                stride,
                wl_shm::Format::Argb8888,
            ) {
                Ok(buffer) => buffer,
                Err(_) => return,
            };
            let mut rgba = vec![
                PremultipliedRgbaColor {
                    red: 0,
                    green: 0,
                    blue: 0,
                    alpha: 0,
                };
                (width * height) as usize
            ];
            renderer.render(rgba.as_mut_slice(), width as usize);
            for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(rgba.iter()) {
                dst[0] = src.blue;
                dst[1] = src.green;
                dst[2] = src.red;
                dst[3] = src.alpha;
            }
            layer
                .wl_surface()
                .damage_buffer(0, 0, width as i32, height as i32);
            layer.wl_surface().frame(&qh, layer.wl_surface().clone());
            let _ = buffer.attach_to(layer.wl_surface());
            layer.commit();
        });
        let _ = rendered;
    }
}

pub fn run_ai_surfaces(
    prompt: Rc<MinimalSoftwareWindow>,
    history: Rc<MinimalSoftwareWindow>,
    quit: Arc<AtomicBool>,
    visible_flag: Arc<AtomicBool>,
    options: AiSurfaceOptions,
) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|error| format!("wayland connect: {error}"))?;
    let (globals, mut event_queue) =
        registry_queue_init(&conn).map_err(|error| format!("registry: {error}"))?;
    let qh = event_queue.handle();

    let mut state = AiState {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm: Shm::bind(&globals, &qh).map_err(|error| format!("wl_shm: {error}"))?,
        compositor: CompositorState::bind(&globals, &qh)
            .map_err(|error| format!("wl_compositor: {error}"))?,
        layer_shell: LayerShell::bind(&globals, &qh)
            .map_err(|error| format!("wlr-layer-shell unavailable: {error}"))?,
        qh: qh.clone(),
        prompt,
        history,
        prompt_height: options.prompt_height,
        history_width: options.sidebar_width,
        history_height: options.sidebar_height,
        margin: options.margin,
        output_name: options.output_name,
        instances: Vec::new(),
        pointer: None,
        keyboard: None,
        focused_kind: None,
        exit: false,
        quit,
        visible_flag,
    };

    loop {
        slint::platform::update_timers_and_animations();
        crate::platform::drain_pending_closures();
        if state.exit || state.quit.load(Ordering::Relaxed) {
            break;
        }
        state.sync_visibility()?;
        state.draw_all();

        event_queue
            .flush()
            .map_err(|error| format!("flush: {error}"))?;
        event_queue
            .dispatch_pending(&mut state)
            .map_err(|error| format!("dispatch: {error}"))?;
        if state.exit {
            break;
        }
        event_queue
            .roundtrip(&mut state)
            .map_err(|error| format!("roundtrip: {error}"))?;
        std::thread::sleep(Duration::from_millis(4));
    }
    Ok(())
}

impl CompositorHandler for AiState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.draw_all();
    }
}

impl OutputHandler for AiState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for AiState {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        let _ = self.prompt.hide();
        self.destroy_surfaces();
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let (width, height) = configure.new_size;
        let dims = if let Some(instance) = self.instance_for_layer_mut(layer) {
            instance.width = if width > 0 { width } else { instance.width };
            instance.height = if height > 0 { height } else { instance.height };
            instance.configured = true;
            Some((instance.kind, instance.width, instance.height))
        } else {
            None
        };
        if let Some((kind, width, height)) = dims {
            let window = self.window_for(kind).clone();
            window.set_size(PhysicalSize::new(width, height));
            let needed = (width as usize) * (height as usize) * 4;
            if let Ok(pool) = SlotPool::new(needed.max(4096), &self.shm)
                && let Some(instance) = self.instance_for_layer_mut(layer)
            {
                instance.pool = pool;
            }
            window.request_redraw();
        }
    }
}

impl SeatHandler for AiState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && self.pointer.is_none()
            && let Ok(pointer) = self.seat_state.get_pointer(qh, &seat)
        {
            self.pointer = Some(pointer);
        }
        if capability == Capability::Keyboard
            && self.keyboard.is_none()
            && let Ok(keyboard) = self.seat_state.get_keyboard(qh, &seat, None)
        {
            self.keyboard = Some(keyboard);
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for AiState {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        use PointerEventKind::*;
        for event in events {
            let Some(kind) = self.instance_for_surface(&event.surface) else {
                continue;
            };
            let window = self.window_for(kind).clone();
            let pos = LogicalPosition::new(event.position.0 as f32, event.position.1 as f32);
            match event.kind {
                Enter { .. } | Motion { .. } => {
                    window.dispatch_event(WindowEvent::PointerMoved { position: pos });
                }
                Leave { .. } => window.dispatch_event(WindowEvent::PointerExited),
                Press { button, .. } => {
                    if let Some(button) = map_button(button) {
                        window.dispatch_event(WindowEvent::PointerPressed {
                            position: pos,
                            button,
                        });
                    }
                }
                Release { button, .. } => {
                    if let Some(button) = map_button(button) {
                        window.dispatch_event(WindowEvent::PointerReleased {
                            position: pos,
                            button,
                        });
                    }
                }
                Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    let dx = -horizontal.absolute as f32;
                    let dy = -vertical.absolute as f32;
                    if dx != 0.0 || dy != 0.0 {
                        window.dispatch_event(WindowEvent::PointerScrolled {
                            position: pos,
                            delta_x: dx,
                            delta_y: dy,
                        });
                    }
                }
            }
            window.request_redraw();
        }
    }
}

impl KeyboardHandler for AiState {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        if let Some(kind) = self.instance_for_surface(surface) {
            self.focused_kind = Some(kind);
            self.window_for(kind)
                .dispatch_event(WindowEvent::WindowActiveChanged(true));
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        if let Some(kind) = self.instance_for_surface(surface) {
            self.focused_kind = None;
            self.window_for(kind)
                .dispatch_event(WindowEvent::WindowActiveChanged(false));
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let Some(kind) = self.focused_kind else {
            return;
        };
        let Some(text) = keysym_to_slint_text(&event) else {
            return;
        };
        if text == SharedString::from(Key::Escape) {
            let _ = self.prompt.hide();
            let _ = self.history.hide();
            self.visible_flag.store(false, Ordering::Relaxed);
            self.destroy_surfaces();
            return;
        }
        self.window_for(kind)
            .dispatch_event(WindowEvent::KeyPressed { text });
        self.window_for(kind).request_redraw();
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let Some(kind) = self.focused_kind else {
            return;
        };
        if let Some(text) = keysym_to_slint_text(&event) {
            self.window_for(kind)
                .dispatch_event(WindowEvent::KeyReleased { text });
            self.window_for(kind).request_redraw();
        }
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _modifiers: Modifiers,
    ) {
    }

    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _info: RepeatInfo,
    ) {
    }
}

fn map_button(button: u32) -> Option<PointerEventButton> {
    match button {
        0x110 => Some(PointerEventButton::Left),
        0x111 => Some(PointerEventButton::Middle),
        0x112 => Some(PointerEventButton::Right),
        _ => None,
    }
}

fn keysym_to_slint_text(event: &KeyEvent) -> Option<SharedString> {
    let special: Option<SharedString> = match event.keysym {
        Keysym::Escape => Some(Key::Escape.into()),
        Keysym::Return | Keysym::KP_Enter => Some(Key::Return.into()),
        Keysym::BackSpace => Some(Key::Backspace.into()),
        Keysym::Tab | Keysym::ISO_Left_Tab => Some(Key::Tab.into()),
        Keysym::Delete | Keysym::KP_Delete => Some(Key::Delete.into()),
        Keysym::Left | Keysym::KP_Left => Some(Key::LeftArrow.into()),
        Keysym::Right | Keysym::KP_Right => Some(Key::RightArrow.into()),
        Keysym::Up | Keysym::KP_Up => Some(Key::UpArrow.into()),
        Keysym::Down | Keysym::KP_Down => Some(Key::DownArrow.into()),
        Keysym::Home | Keysym::KP_Home => Some(Key::Home.into()),
        Keysym::End | Keysym::KP_End => Some(Key::End.into()),
        Keysym::Page_Up | Keysym::KP_Page_Up => Some(Key::PageUp.into()),
        Keysym::Page_Down | Keysym::KP_Page_Down => Some(Key::PageDown.into()),
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    if let Some(ref utf8) = event.utf8
        && !utf8.is_empty()
    {
        return Some(SharedString::from(utf8.as_str()));
    }
    event
        .keysym
        .key_char()
        .map(|character| SharedString::from(character.to_string().as_str()))
}

impl ProvidesRegistryState for AiState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

impl ShmHandler for AiState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_registry!(AiState);
delegate_compositor!(AiState);
delegate_output!(AiState);
delegate_shm!(AiState);
delegate_seat!(AiState);
delegate_pointer!(AiState);
smithay_client_toolkit::delegate_keyboard!(AiState);
delegate_layer!(AiState);

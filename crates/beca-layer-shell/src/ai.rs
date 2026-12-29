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
    pub prompt_width: u32,
    pub prompt_height: u32,
    pub sidebar_width: u32,
    pub sidebar_height: u32,
    pub margin: u32,
    pub output_name: Option<String>,
    pub output_width: u32,
    pub output_height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Move,
    ResizeTop,
    ResizeLeft,
    ResizeRight,
    ResizeBottom,
    ResizeBottomRight,
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    kind: AiSurfaceKind,
    mode: DragMode,
    last_local: (f64, f64),
}

#[derive(Debug, Clone, Copy)]
struct SurfaceGeom {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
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
    prompt_geom: SurfaceGeom,
    history_geom: SurfaceGeom,
    output_name: Option<String>,
    output_width: u32,
    output_height: u32,
    instances: Vec<AiInstance>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    focused_kind: Option<AiSurfaceKind>,
    drag: Option<DragState>,
    modifiers: Modifiers,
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

    fn geom_for(&self, kind: AiSurfaceKind) -> SurfaceGeom {
        match kind {
            AiSurfaceKind::Prompt => self.prompt_geom,
            AiSurfaceKind::History => self.history_geom,
        }
    }

    fn geom_for_mut(&mut self, kind: AiSurfaceKind) -> &mut SurfaceGeom {
        match kind {
            AiSurfaceKind::Prompt => &mut self.prompt_geom,
            AiSurfaceKind::History => &mut self.history_geom,
        }
    }

    fn anchor_for(kind: AiSurfaceKind) -> Anchor {
        match kind {
            AiSurfaceKind::Prompt => Anchor::BOTTOM | Anchor::LEFT,
            AiSurfaceKind::History => Anchor::TOP | Anchor::LEFT,
        }
    }

    fn margins_for(&self, kind: AiSurfaceKind) -> (i32, i32, i32, i32) {
        let g = self.geom_for(kind);
        match kind {
            AiSurfaceKind::Prompt => {
                let bottom = (self.output_height as i32 - g.y - g.height as i32).max(0);
                (0, 0, bottom, g.x.max(0))
            }
            AiSurfaceKind::History => (g.y.max(0), 0, 0, g.x.max(0)),
        }
    }

    fn clamp_geom(&self, kind: AiSurfaceKind, mut g: SurfaceGeom) -> SurfaceGeom {
        let min_w = match kind {
            AiSurfaceKind::Prompt => 320,
            AiSurfaceKind::History => 260,
        };
        let min_h = match kind {
            AiSurfaceKind::Prompt => 64,
            AiSurfaceKind::History => 220,
        };
        let max_w = self.output_width.max(min_w);
        let max_h = self.output_height.max(min_h);
        g.width = g.width.clamp(min_w, max_w);
        g.height = g.height.clamp(min_h, max_h);
        let max_x = (self.output_width as i32 - g.width as i32).max(0);
        let max_y = (self.output_height as i32 - g.height as i32).max(0);
        g.x = g.x.clamp(0, max_x);
        g.y = g.y.clamp(0, max_y);
        g
    }

    fn apply_geom(&mut self, kind: AiSurfaceKind) {
        let geom = self.geom_for(kind);
        let (top, right, bottom, left) = self.margins_for(kind);
        let window = self.window_for(kind).clone();
        window.set_size(PhysicalSize::new(geom.width, geom.height));
        let anchor = Self::anchor_for(kind);
        let needed = (geom.width as usize) * (geom.height as usize) * 4;
        for instance in &mut self.instances {
            if instance.kind != kind {
                continue;
            }
            instance.width = geom.width;
            instance.height = geom.height;
            instance.layer.set_anchor(anchor);
            instance.layer.set_size(geom.width, geom.height);
            instance.layer.set_margin(top, right, bottom, left);
            instance.layer.commit();
            if let Ok(pool) = SlotPool::new(needed.max(4096), &self.shm) {
                instance.pool = pool;
            }
            instance.configured = true;
        }
        window.request_redraw();
    }

    fn create_surfaces(&mut self) -> Result<(), String> {
        let output = self.selected_output();

        for (kind, window) in [
            (AiSurfaceKind::Prompt, self.prompt.clone()),
            (AiSurfaceKind::History, self.history.clone()),
        ] {
            let geom = self.geom_for(kind);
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
            layer.set_anchor(Self::anchor_for(kind));
            layer.set_size(geom.width, geom.height);
            let (top, right, bottom, left) = self.margins_for(kind);
            layer.set_margin(top, right, bottom, left);
            layer.set_exclusive_zone(0);
            // O prompt precisa de exclusividade de teclado para receber
            // digitação (TextInput). O histórico não precisa.
            layer.set_keyboard_interactivity(match kind {
                AiSurfaceKind::Prompt => KeyboardInteractivity::Exclusive,
                AiSurfaceKind::History => KEYBOARD_NONE,
            });
            layer.commit();
            window.set_size(PhysicalSize::new(geom.width, geom.height));

            let pool = SlotPool::new((geom.width * geom.height * 4) as usize, &self.shm)
                .map_err(|error| format!("ai shm pool: {error}"))?;
            self.instances.push(AiInstance {
                kind,
                layer,
                pool,
                width: geom.width,
                height: geom.height,
                configured: false,
            });
        }
        Ok(())
    }

    fn destroy_surfaces(&mut self) {
        self.instances.clear();
        self.focused_kind = None;
        self.drag = None;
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

    fn drag_mode_for(&self, kind: AiSurfaceKind, local: (f64, f64)) -> Option<DragMode> {
        let (x, y) = local;
        let g = self.geom_for(kind);
        let w = g.width as f64;
        let h = g.height as f64;
        let edge = 8.0;
        match kind {
            AiSurfaceKind::Prompt => {
                if y <= edge {
                    Some(DragMode::ResizeTop)
                } else if x <= edge {
                    Some(DragMode::ResizeLeft)
                } else if x >= w - edge {
                    Some(DragMode::ResizeRight)
                } else if y <= 30.0 {
                    Some(DragMode::Move)
                } else {
                    None
                }
            }
            AiSurfaceKind::History => {
                let in_bottom_right = x >= w - 18.0 && y >= h - 18.0;
                let in_right = x >= w - edge;
                let in_bottom = y >= h - edge;
                if in_bottom_right {
                    Some(DragMode::ResizeBottomRight)
                } else if in_right {
                    Some(DragMode::ResizeRight)
                } else if in_bottom {
                    Some(DragMode::ResizeBottom)
                } else if y <= 56.0 && x <= (w - 150.0).max(80.0) {
                    Some(DragMode::Move)
                } else {
                    None
                }
            }
        }
    }

    fn apply_drag(&mut self, local: (f64, f64)) {
        let Some(drag) = self.drag else { return };
        let dx = (local.0 - drag.last_local.0).round() as i32;
        let dy = (local.1 - drag.last_local.1).round() as i32;
        if dx == 0 && dy == 0 {
            return;
        }
        let old = self.geom_for(drag.kind);
        let mut g = old;
        match drag.mode {
            DragMode::Move => {
                g.x += dx;
                g.y += dy;
            }
            DragMode::ResizeTop => {
                let new_y = g.y + dy;
                let bottom = g.y + g.height as i32;
                let new_h = (bottom - new_y).max(64);
                g.y = bottom - new_h;
                g.height = new_h as u32;
            }
            DragMode::ResizeLeft => {
                let new_x = g.x + dx;
                let right = g.x + g.width as i32;
                let new_w = (right - new_x).max(260);
                g.x = right - new_w;
                g.width = new_w as u32;
            }
            DragMode::ResizeRight => {
                g.width = (g.width as i32 + dx).max(260) as u32;
            }
            DragMode::ResizeBottom => {
                g.height = (g.height as i32 + dy).max(220) as u32;
            }
            DragMode::ResizeBottomRight => {
                g.width = (g.width as i32 + dx).max(260) as u32;
                g.height = (g.height as i32 + dy).max(220) as u32;
            }
        }
        g = self.clamp_geom(drag.kind, g);
        let origin_shift_x = g.x - old.x;
        let origin_shift_y = g.y - old.y;
        *self.geom_for_mut(drag.kind) = g;
        if let Some(drag) = self.drag.as_mut() {
            // Compensate: next local will be shifted by -origin_shift when surface moves.
            drag.last_local = (
                local.0 - origin_shift_x as f64,
                local.1 - origin_shift_y as f64,
            );
        }
        self.apply_geom(drag.kind);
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

    let output_width = options.output_width.max(640);
    let output_height = options.output_height.max(480);
    let margin = options.margin as i32;
    let prompt_width = options
        .prompt_width
        .min((output_width as i32 - margin * 2).max(320) as u32)
        .max(320);
    let prompt_height = options.prompt_height.clamp(64, output_height);
    let sidebar_width = options.sidebar_width.clamp(260, output_width);
    let sidebar_height = options
        .sidebar_height
        .min((output_height as i32 - margin * 2).max(220) as u32)
        .max(220);
    let prompt_x = ((output_width as i32 - prompt_width as i32) / 2).max(0);
    let prompt_y = (output_height as i32 - prompt_height as i32).max(0); // flush to bottom
    let history_x = margin.max(0);
    let history_y = ((output_height as i32 - sidebar_height as i32) / 2).max(0);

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
        prompt_geom: SurfaceGeom {
            x: prompt_x,
            y: prompt_y,
            width: prompt_width,
            height: prompt_height,
        },
        history_geom: SurfaceGeom {
            x: history_x,
            y: history_y,
            width: sidebar_width,
            height: sidebar_height,
        },
        output_name: options.output_name,
        output_width,
        output_height,
        instances: Vec::new(),
        pointer: None,
        keyboard: None,
        focused_kind: None,
        drag: None,
        modifiers: Modifiers {
            ctrl: false,
            alt: false,
            shift: false,
            caps_lock: false,
            logo: false,
            num_lock: false,
        },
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
            if width > 0 {
                instance.width = width;
            }
            if height > 0 {
                instance.height = height;
            }
            instance.configured = true;
            Some((instance.kind, instance.width, instance.height))
        } else {
            None
        };
        if let Some((kind, width, height)) = dims {
            {
                let geom = self.geom_for_mut(kind);
                geom.width = width;
                geom.height = height;
            }
            let geom = self.clamp_geom(kind, self.geom_for(kind));
            *self.geom_for_mut(kind) = geom;
            let window = self.window_for(kind).clone();
            window.set_size(PhysicalSize::new(geom.width, geom.height));
            let needed = (geom.width as usize) * (geom.height as usize) * 4;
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
            let local = (event.position.0, event.position.1);
            let pos = LogicalPosition::new(local.0 as f32, local.1 as f32);
            let window = self.window_for(kind).clone();

            match event.kind {
                Enter { .. } => {
                    window.dispatch_event(WindowEvent::PointerMoved { position: pos });
                }
                Motion { .. } => {
                    if let Some(drag) = self.drag
                        && drag.kind == kind
                    {
                        self.apply_drag(local);
                        continue;
                    }
                    window.dispatch_event(WindowEvent::PointerMoved { position: pos });
                }
                Leave { .. } => {
                    if self.drag.map(|d| d.kind) == Some(kind) {
                        self.drag = None;
                    }
                    window.dispatch_event(WindowEvent::PointerExited);
                }
                Press { button, .. } => {
                    if let Some(btn) = map_button(button) {
                        if btn == PointerEventButton::Left
                            && let Some(mode) = self.drag_mode_for(kind, local)
                        {
                            self.drag = Some(DragState {
                                kind,
                                mode,
                                last_local: local,
                            });
                            continue;
                        }
                        window.dispatch_event(WindowEvent::PointerPressed {
                            position: pos,
                            button: btn,
                        });
                    }
                }
                Release { button, .. } => {
                    if let Some(btn) = map_button(button) {
                        if btn == PointerEventButton::Left
                            && let Some(drag) = self.drag
                            && drag.kind == kind
                        {
                            self.apply_drag(local);
                            self.drag = None;
                            continue;
                        }
                        window.dispatch_event(WindowEvent::PointerReleased {
                            position: pos,
                            button: btn,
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
        modifiers: Modifiers,
    ) {
        let Some(kind) = self.focused_kind else {
            self.modifiers = modifiers;
            return;
        };
        let window = self.window_for(kind).clone();
        let changes = [
            (self.modifiers.shift, modifiers.shift, Key::Shift),
            (self.modifiers.ctrl, modifiers.ctrl, Key::Control),
            (self.modifiers.alt, modifiers.alt, Key::Alt),
            (self.modifiers.logo, modifiers.logo, Key::Meta),
        ];
        for (old, new, key) in changes {
            if old == new {
                continue;
            }
            let text: SharedString = key.into();
            if new {
                window.dispatch_event(WindowEvent::KeyPressed { text });
            } else {
                window.dispatch_event(WindowEvent::KeyReleased { text });
            }
        }
        self.modifiers = modifiers;
        window.request_redraw();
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

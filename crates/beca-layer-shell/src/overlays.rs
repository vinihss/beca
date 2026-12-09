use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_layer, delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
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
    protocol::{wl_output, wl_shm, wl_surface},
};

#[derive(Clone, Copy, Debug)]
pub enum OverlayAnchor {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
    TopCenter,
    BottomCenter,
}

impl OverlayAnchor {
    fn to_layer_anchor(self) -> Anchor {
        match self {
            Self::TopRight => Anchor::TOP | Anchor::RIGHT,
            Self::TopLeft => Anchor::TOP | Anchor::LEFT,
            Self::BottomRight => Anchor::BOTTOM | Anchor::RIGHT,
            Self::BottomLeft => Anchor::BOTTOM | Anchor::LEFT,
            Self::TopCenter => Anchor::TOP,
            Self::BottomCenter => Anchor::BOTTOM,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OverlaySurfaceOptions {
    pub namespace: &'static str,
    pub width: u32,
    pub height: u32,
    pub anchor: OverlayAnchor,
    pub margin_top: i32,
    pub margin_right: i32,
    pub margin_bottom: i32,
    pub margin_left: i32,
    pub exclusive_zone: i32,
    pub click_through: bool,
}

struct SurfaceInst {
    window: Rc<MinimalSoftwareWindow>,
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    click_through: bool,
    opts: OverlaySurfaceOptions,
}

struct State {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    compositor: CompositorState,
    layer_shell: LayerShell,
    qh: QueueHandle<Self>,
    surfaces: Vec<SurfaceInst>,
    exit: bool,
}

impl State {
    fn maybe_sync_visibility(&mut self) -> Result<(), String> {
        for inst in &mut self.surfaces {
            let visible = inst.window.is_visible();
            if inst.click_through {
                // always click-through (set once, but keep safe)
                if let Ok(region) = Region::new(&self.compositor) {
                    inst.layer.set_input_region(Some(region.wl_region()));
                }
                continue;
            }
            // Interactive surfaces (notifications): when hidden/empty, use empty input region.
            if !visible {
                if let Ok(region) = Region::new(&self.compositor) {
                    inst.layer.set_input_region(Some(region.wl_region()));
                }
            } else {
                inst.layer.set_input_region(None);
            }
            inst.layer.commit();
        }
        Ok(())
    }

    fn sync_sizes(&mut self) {
        for inst in &mut self.surfaces {
            let size = inst.window.size();
            let w = size.width.max(1);
            let h = size.height.max(1);
            if w != inst.width || h != inst.height {
                inst.width = w;
                inst.height = h;
                inst.layer.set_size(w, h);
                if let Ok(pool) = SlotPool::new((w as usize) * (h as usize) * 4, &self.shm) {
                    inst.pool = pool;
                }
                inst.layer.commit();
            }
        }
    }

    fn draw(&mut self) {
        for inst in &mut self.surfaces {
            if !inst.configured {
                continue;
            }
            let width = inst.width.max(1);
            let height = inst.height.max(1);
            let stride = width as i32 * 4;
            let visible = inst.window.is_visible();
            if !visible {
                // Keep mapped but transparent/click-through.
                if let Ok((buffer, canvas)) = inst.pool.create_buffer(
                    width as i32,
                    height as i32,
                    stride,
                    wl_shm::Format::Argb8888,
                ) {
                    canvas.fill(0);
                    inst.layer
                        .wl_surface()
                        .damage_buffer(0, 0, width as i32, height as i32);
                    let _ = buffer.attach_to(inst.layer.wl_surface());
                    inst.layer.commit();
                }
                continue;
            }
            inst.window.draw_if_needed(|renderer| {
                let Ok((buffer, canvas)) = inst.pool.create_buffer(
                    width as i32,
                    height as i32,
                    stride,
                    wl_shm::Format::Argb8888,
                ) else {
                    return;
                };
                let mut rgba = vec![
                    PremultipliedRgbaColor {
                        red: 0,
                        green: 0,
                        blue: 0,
                        alpha: 0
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
                inst.layer
                    .wl_surface()
                    .damage_buffer(0, 0, width as i32, height as i32);
                inst.layer
                    .wl_surface()
                    .frame(&self.qh, inst.layer.wl_surface().clone());
                let _ = buffer.attach_to(inst.layer.wl_surface());
                inst.layer.commit();
            });
        }
    }
}

pub fn run_overlay_surfaces(
    windows: Vec<(Rc<MinimalSoftwareWindow>, OverlaySurfaceOptions)>,
) -> Result<(), String> {
    crate::platform::reset_quit_flag();
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
    let (globals, mut event_queue) =
        registry_queue_init(&conn).map_err(|e| format!("registry: {e}"))?;
    let qh = event_queue.handle();
    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor: {e}"))?;
    let layer_shell =
        LayerShell::bind(&globals, &qh).map_err(|e| format!("wlr-layer-shell unavailable: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;

    let mut state = State {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm,
        compositor,
        layer_shell,
        qh: qh.clone(),
        surfaces: Vec::new(),
        exit: false,
    };

    for (window, opts) in windows {
        let surface = state.compositor.create_surface(&qh);
        let layer = state.layer_shell.create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some(opts.namespace),
            None,
        );
        layer.set_anchor(opts.anchor.to_layer_anchor());
        layer.set_margin(
            opts.margin_top,
            opts.margin_right,
            opts.margin_bottom,
            opts.margin_left,
        );
        layer.set_size(opts.width, opts.height);
        layer.set_exclusive_zone(opts.exclusive_zone);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        if opts.click_through {
            let region =
                Region::new(&state.compositor).map_err(|e| format!("input region: {e}"))?;
            layer.set_input_region(Some(region.wl_region()));
        }
        layer.commit();
        window.set_size(slint::PhysicalSize::new(opts.width, opts.height));
        let pool = SlotPool::new((opts.width * opts.height * 4) as usize, &state.shm)
            .map_err(|e| format!("shm pool: {e}"))?;
        state.surfaces.push(SurfaceInst {
            window,
            layer,
            pool,
            width: opts.width,
            height: opts.height,
            configured: false,
            click_through: opts.click_through,
            opts,
        });
    }

    loop {
        crate::platform::drain_pending_closures();
        slint::platform::update_timers_and_animations();
        if crate::platform::quit_requested() || state.exit {
            break;
        }
        state.maybe_sync_visibility()?;
        state.sync_sizes();
        state.draw();
        event_queue.flush().map_err(|e| format!("flush: {e}"))?;
        event_queue
            .dispatch_pending(&mut state)
            .map_err(|e| format!("dispatch: {e}"))?;
        event_queue
            .roundtrip(&mut state)
            .map_err(|e| format!("roundtrip: {e}"))?;
        std::thread::sleep(Duration::from_millis(4));
    }
    Ok(())
}

impl CompositorHandler for State {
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
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
}
impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(inst) = self.surfaces.iter().find(|i| &i.layer == layer) {
            let _ = inst.window.hide();
        }
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(inst) = self.surfaces.iter_mut().find(|i| &i.layer == layer) {
            let (w, h) = configure.new_size;
            inst.width = if w == 0 { inst.opts.width } else { w };
            inst.height = if h == 0 { inst.opts.height } else { h };
            inst.window.set_size(slint::PhysicalSize::new(
                inst.width.max(1),
                inst.height.max(1),
            ));
            inst.configured = true;
        }
    }
}
impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
delegate_compositor!(State);
delegate_output!(State);
delegate_shm!(State);
delegate_layer!(State);
delegate_registry!(State);
impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState,];
}

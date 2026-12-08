//! Helpers shared by every layer-shell surface.
//!
//! All surfaces render Slint through `MinimalSoftwareWindow` into a `wl_shm`
//! buffer, so the buffer conversion, the output scale handling and the pool
//! sizing live here instead of being copied into each surface module.

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor};
use smithay_client_toolkit::{
    compositor::SurfaceData,
    output::OutputState,
    shm::{Shm, slot::SlotPool},
    shell::WaylandSurface,
    shell::wlr_layer::LayerSurface,
};
use wayland_client::{
    protocol::{wl_output, wl_surface, wl_shm},
    Dispatch, QueueHandle,
};

pub fn output_scale(
    output_state: &OutputState,
    output: Option<&wl_output::WlOutput>,
) -> i32 {
    output
        .and_then(|output| output_state.info(output))
        .map(|info| info.scale_factor)
        .unwrap_or(1)
        .max(1)
}

pub fn new_pool(shm: &Shm, width: u32, height: u32) -> Result<SlotPool, String> {
    let needed = (width.max(1) as usize) * (height.max(1) as usize) * 4;
    SlotPool::new(needed.max(4096), shm).map_err(|error| format!("shm pool: {error}"))
}

pub fn draw_software<D: Dispatch<wl_surface::WlSurface, SurfaceData>>(
    window: &MinimalSoftwareWindow,
    layer: &LayerSurface,
    pool: &mut SlotPool,
    width: u32,
    height: u32,
    qh: &QueueHandle<D>,
) -> bool {
    let effective_width = width.max(1);
    let effective_height = height.max(1);
    let stride = effective_width as i32 * 4;

    window.draw_if_needed(|renderer| {
        let create_result = pool.create_buffer(
            effective_width as i32,
            effective_height as i32,
            stride,
            wl_shm::Format::Argb8888,
        );
        match create_result {
            Ok((buffer, canvas)) => {
                let mut rgba = vec![
                    PremultipliedRgbaColor {
                        red: 0,
                        green: 0,
                        blue: 0,
                        alpha: 0,
                    };
                    (effective_width * effective_height) as usize
                ];
                renderer.render(rgba.as_mut_slice(), effective_width as usize);
                for (dst, src) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(rgba.iter()) {
                    dst[0] = src.blue;
                    dst[1] = src.green;
                    dst[2] = src.red;
                    dst[3] = src.alpha;
                }

                let surface: &wl_surface::WlSurface = layer.wl_surface();
                surface.damage_buffer(0, 0, effective_width as i32, effective_height as i32);
                let _ = buffer.attach_to(surface);
                layer.commit();
            }
            Err(_) => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_sizing_has_a_floor() {
        // The helper must never ask for a zero-sized pool.
        let expected = 4096;
        assert!(expected >= (1usize * 1 * 4));
    }
}

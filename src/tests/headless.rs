use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{Size, Transform};

use crate::state::DriftWm;

/// Create a fake `HEADLESS-{n}` output the way the real backends do — mode,
/// wl_output global — then hand it to [`DriftWm::output_connected`] for the
/// backend-independent connect policy (layout position, per-output viewport
/// state, focus/pointer bootstrap, Space mapping). Skips only the renderer,
/// dmabuf global, and render timer a real backend also installs. Outputs tile
/// left-to-right by creation order. Returns the output plus its `GlobalId`, so
/// the fixture can later disable/remove the global on disconnect.
pub fn add_output(state: &mut DriftWm, n: u8, size: (u16, u16)) -> (Output, GlobalId) {
    add_output_with_saved(state, n, size, &std::collections::HashMap::new())
}

/// Like [`add_output`] but hands `output_connected` a per-output camera seed,
/// exercising the fresh-boot camera restore the durable session store drives.
pub fn add_output_with_saved(
    state: &mut DriftWm,
    n: u8,
    size: (u16, u16),
    saved: &std::collections::HashMap<String, (crate::state::CameraSeed, f64)>,
) -> (Output, GlobalId) {
    add_output_full(state, n, size, saved, None, None)
}

/// Like [`add_output`] but at a fractional output scale.
pub fn add_output_scaled(
    state: &mut DriftWm,
    n: u8,
    size: (u16, u16),
    scale: f64,
) -> (Output, GlobalId) {
    add_output_full(
        state,
        n,
        size,
        &std::collections::HashMap::new(),
        Some(Scale::Fractional(scale)),
        None,
    )
}

/// Like [`add_output`] but on a panel `size_mm` large, at the scale the udev
/// backend connects it at: its config entry's, else the one for its size.
pub fn add_output_sized(
    state: &mut DriftWm,
    n: u8,
    size: (u16, u16),
    size_mm: (i32, i32),
) -> (Output, GlobalId) {
    add_output_full(
        state,
        n,
        size,
        &std::collections::HashMap::new(),
        None,
        Some(size_mm),
    )
}

fn add_output_full(
    state: &mut DriftWm,
    n: u8,
    size: (u16, u16),
    saved: &std::collections::HashMap<String, (crate::state::CameraSeed, f64)>,
    scale: Option<Scale>,
    size_mm: Option<(i32, i32)>,
) -> (Output, GlobalId) {
    let output = Output::new(
        format!("HEADLESS-{n}"),
        PhysicalProperties {
            size: size_mm.unwrap_or((0, 0)).into(),
            subpixel: Subpixel::Unknown,
            make: "driftwm".to_string(),
            model: "headless".to_string(),
            serial_number: n.to_string(),
        },
    );

    let mode = Mode {
        size: Size::from((i32::from(size.0), i32::from(size.1))),
        refresh: 60_000,
    };
    let scale =
        scale.or_else(|| size_mm.map(|_| Scale::Fractional(state.connect_scale(&output, mode))));
    output.change_current_state(Some(mode), Some(Transform::Normal), scale, None);
    output.set_preferred(mode);
    let global = output.create_global::<DriftWm>(&state.display_handle);
    state.output_globals.insert(output.name(), global.clone());

    state.output_connected(&output, saved);
    state.make_room_for(std::slice::from_ref(&output), &[]);

    (output, global)
}

# Smithay API Reference

Quick reference for key smithay APIs used in driftwm, at the rev pinned in
`Cargo.toml` — source in `~/.cargo/git/checkouts/smithay-*/<rev>/`.

## Dispatch2 (rev `0eee9828`)

Every `delegate_<protocol>!` macro is gone. Protocol dispatch is implemented on the **user-data type** through `smithay::wayland::{Dispatch2, GlobalDispatch2}` (methods take `&self` plus `state: &mut State`), and one `smithay::delegate_dispatch2!(DriftWm);` (`src/handlers/mod.rs`) blanket-implements wayland-server's `Dispatch<I, U>` / `GlobalDispatch<I, U>` for every `U: Dispatch2<I, DriftWm>` / `GlobalDispatch2<I, DriftWm>`. `smithay::wayland::GlobalData` is the unit user data smithay uses for manager objects.

- driftwm's own protocols under `src/protocols/` keep their hand-written `impl<D> Dispatch<I, U, D> for <State>` plus `wayland_server::delegate_dispatch!` macros. They coexist with the blanket impl because rustc can rely on the negative fact `U: !Dispatch2<I, DriftWm>` — `DriftWm` appears in the trait ref, so the bin crate is the only one that could ever add that impl (`(): Dispatch2<I, DriftWm>` is *knowable*, unlike the classic `impl<T: Display>` overlap).
- What cannot coexist is intercepting a **smithay** user-data type whose `Dispatch2` impl holds for every `D`: a hand-written `impl Dispatch<I, U> for DriftWm` for it overlaps the blanket. smithay's virtual-keyboard data (`VirtualKeyboardUserData`, not generic) is not such a type: its `Dispatch2` impl needs `D: VirtualKeyboardHandler`, and requests reach the compositor as `process_virtual_keyboard_event(InputEvent<VirtualKeyboardBackend>)`. driftwm implements no `VirtualKeyboardHandler` and keeps its own copy of the protocol (`src/protocols/virtual_keyboard.rs`, with driftwm-owned data types implementing `Dispatch2`); `todo.md` lists what a port to the handler-based one carries over.
- A `Dispatch2::request` on a `#[non_exhaustive]` request enum needs a catch-all arm; smithay writes `_ => unreachable!()`, driftwm's vendored copy `_ => {}`.

## PointerGrab System

### `PointerGrab<D>` trait
Source: `src/input/pointer/grab.rs`

15-method trait (13 events, `start_data`, `unset`) for intercepting pointer events during a grab:
```rust
trait PointerGrab<D: SeatHandler>: Send + Downcast {
    fn motion(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>,
              focus: Option<(PointerFocus, Point<f64, Logical>)>, event: &MotionEvent);
    fn relative_motion(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>,
                       focus: Option<(PointerFocus, Point<f64, Logical>)>, event: &RelativeMotionEvent);
    fn button(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>, event: &ButtonEvent);
    fn axis(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>, details: AxisFrame);
    fn frame(&mut self, data: &mut D, handle: &mut PointerInnerHandle<'_, D>);
    fn gesture_swipe_begin/update/end(...);  // 3 methods
    fn gesture_pinch_begin/update/end(...);  // 3 methods
    fn gesture_hold_begin/end(...);          // 2 methods
    fn start_data(&self) -> &GrabStartData<D>;
    fn unset(&mut self, data: &mut D);
}
```

### `GrabStartData<D>`
```rust
pub struct GrabStartData<D: SeatHandler> {
    pub focus: Option<(<D as SeatHandler>::PointerFocus, Point<f64, Logical>)>,
    pub button: u32,
    pub location: Point<f64, Logical>,
}
```

### `PointerHandle` (external API)
```rust
impl PointerHandle<D> {
    fn set_grab(&self, data: &mut D, grab: G, serial: Serial, focus: Focus);
    fn unset_grab(&self, data: &mut D, serial: Serial, time: InputTime);
    fn button(&self, data: &mut D, event: &ButtonEvent);
    // button() updates pressed_buttons BEFORE calling grab.button()
    fn grab_start_data(&self) -> Option<GrabStartData<D>>;
    fn current_location(&self) -> Point<f64, Logical>;
}
```

### `PointerInnerHandle` (inside grab methods)
```rust
impl PointerInnerHandle<'_, D> {
    fn motion(&mut self, data: &mut D, focus: Option<(Focus, Point)>, event: &MotionEvent);
    fn button(&mut self, data: &mut D, event: &ButtonEvent);
    fn axis(&mut self, data: &mut D, details: AxisFrame);
    fn frame(&mut self, data: &mut D);
    fn unset_grab(&mut self, handler: &mut dyn PointerGrab<D>, data: &mut D,
                  serial: Serial, time: InputTime, restore_focus: bool);
    fn current_pressed(&self) -> Vec<u32>;
    fn current_focus(&self) -> Option<(PointerFocus, Point<f64, Logical>)>;
    fn current_location(&self) -> Point<f64, Logical>;
    // + gesture forwarding methods
}
```

### `Focus` enum
```rust
pub enum Focus { Keep, Clear }
```

## Key Patterns

### DataMap (surface user data)
Source: `src/utils/user_data.rs`

```rust
// get_or_insert returns &T (immutable!) — use RefCell for mutation
states.data_map.get_or_insert(|| RefCell::new(MyState::default())).borrow()     // read
states.data_map.get_or_insert(|| RefCell::new(MyState::default())).replace(val) // write
```

### xdg_toplevel::ResizeEdge
Plain enum (NOT bitflags). Values: None=0, Top=1, Bottom=2, Left=4, Right=8,
TopLeft=5, TopRight=9, BottomLeft=6, BottomRight=10.
Use `(edge as u32) & bit` for component checks.

### ToplevelSurface resize protocol
```rust
toplevel.with_pending_state(|state| {
    state.size = Some(new_size);
    state.states.set(xdg_toplevel::State::Resizing);
});
toplevel.send_pending_configure();
```

### Detecting an unacked configure
`XdgToplevelSurfaceRoleAttributes::pending_configures() -> &[ToplevelConfigure]`
is public, reached via `with_states(surface, |s| s.data_map.get::<XdgToplevelSurfaceData>())`
(`XdgToplevelSurfaceData = Mutex<XdgToplevelSurfaceRoleAttributes>`, so
`.lock().unwrap().pending_configures()`). Entries are pruned in `ack_configure`
with `retain(|c| c.serial > serial)`, so non-empty ⇔ the latest configure is not
yet acked. Treat a missing data entry as "no pending" (`unwrap_or(false)`).
Non-empty does **not** imply a pending *resize*: a compositor queues size-less
(`state.size == None`/`(0,0)`, "client picks") configures too, so to detect an
owed resize inspect each `ToplevelConfigure`'s `state.size` for a real
(non-zero) size differing from the committed geometry, not just list length.

Pruning is latched to the `ack_configure` *request* (the acked configure moves
to `last_acked`), not to the commit that applies it — and real clients (GTK4)
ack as soon as they process the event, then keep committing old-size frames
until their next resized render. So "no pending configures" must **not** be
read as "committed geometry is current". To gate on a size transition actually
completing, track it compositor-side off the committed geometry changing (see
`pending_recenter`), not off ack state.

### `send_pending_configure` before the initial configure
`ToplevelSurface::send_pending_configure()` gates on `has_pending_changes()`,
which is `!initial_configure_sent || <server_pending differs>`. So it does **not**
no-op before the initial configure — it forces one out. To flush a mid-session
change (e.g. an Activated flip on focus change) without prematurely sending, and
thereby fragmenting, a batched first-commit configure, guard on
`ToplevelSurface::is_initial_configure_sent()` first. `Window::set_activated(bool)
-> bool` returns whether the hint actually changed, so pair the two: flush only
when `set_activated` reports a change and the initial configure is already out.

### Keyboard modifier state
```rust
let modifiers = self.seat.get_keyboard().unwrap().modifier_state();
if modifiers.alt { ... }
```

## Cursor Rendering

### CursorImageStatus
Source: `src/input/pointer/cursor_image.rs`
```rust
pub enum CursorImageStatus {
    Hidden,
    Named(CursorIcon),       // CursorIcon from cursor_icon crate
    Surface(WlSurface),      // client-provided cursor
}
impl CursorImageStatus {
    pub fn default_named() -> Self { Self::Named(CursorIcon::Default) }
}
```
`CursorIcon::name()` returns CSS cursor names: `"default"`, `"pointer"`, `"grabbing"`, etc.

### CursorShapeManagerState
Source: `src/wayland/cursor_shape.rs`
```rust
// Init: requires TabletSeatHandler impl (even empty)
let state = CursorShapeManagerState::new::<DriftWm>(&display_handle);
// Dispatch: covered by `smithay::delegate_dispatch2!(DriftWm)`.
// Also need: impl TabletSeatHandler for DriftWm {}
```

### Tablet input (`smithay::input::tablet`, rev `0eee9828`)

Tablet handling was rebuilt to the pointer/touch model: the seat logic lives in `smithay::input::tablet` and the `tablet-v2` wire side in `smithay::wayland::tablet_manager`. driftwm's consumer is `src/input/tablet.rs`.

```rust
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait, tool};
use smithay::wayland::tablet_manager::TabletManagerState;

impl TabletSeatHandler for DriftWm {
    type ToolFocus = FocusTarget;            // must impl tool::TabletToolTarget + PartialEq + Clone
    fn tablet_tool_image(&mut self, tool: &TabletToolDescriptor, image: CursorImageStatus) { .. }
    // fn down_grab(..) -> impl TabletToolGrab  — default DownGrab, mirrors ClickGrab
}

let seat = self.seat.tablet_seat();          // TabletSeatTrait
seat.add_wp_tablet(&dh, &TabletDescriptor::from(device));   // device add
let tool = seat.get_tool(&desc).unwrap_or_else(|| seat.add_wp_tool(self, &dh, &desc));
tool.proximity_in(self, under, tablet, &tool::ProximityInEvent { location, axis: Some(frame), serial, time });
tool.axis(self, tool::AxisFrame { pressure: Some(..), ..Default::default() });
tool.motion(self, under, &tool::MotionEvent { location, serial, time });
tool.down(self, &tool::DownEvent { serial, time });    // up / button likewise
tool.frame(self, time);                                  // nothing is framed implicitly any more
tool.proximity_out(self, &tool::ProximityOutEvent { serial, time });
```

- `under` is `Option<(ToolFocus, Point<f64, Logical>)>` and may be `None`; every other call before `proximity_in` is dropped with a warning ("the tool hasn't entered tablet proximity"), so pass `None` rather than skipping `proximity_in`.
- `AxisFrame` has public `Option` fields (`pressure`, `distance`, `tilt`, `rotation`, `slider`, `wheel`) and builder methods; `changed_axes` in `src/input/tablet.rs` fills it from a backend event's `*_has_changed` flags.
- `FocusTarget` forwards `TabletToolTarget` to `WlSurface`'s impl (`src/state/focus.rs`). smithay calls a target's `proximity_out` whether or not its client bound the tool, so anything done there beyond forwarding reaches pointer-only clients too. `TabletSeat::get_tools()` returns a clone of the tool map and releases the seat lock before returning, so a tool handle can be used on the result (there is no callback-taking variant that would hold the lock across it).
- `TabletToolHandle::client_tools(&client) -> impl Iterator<Item = ZwpTabletToolV2>` (`wayland/tablet_manager/tablet_tool.rs`) lists the live `zwp_tablet_tool_v2` instances a client holds for that tool, so non-empty means the client has the tool bound; the mute in `PointerTarget for FocusTarget` (`src/state/focus.rs`) gates `wl_pointer` delivery on it. The `Client` comes from `WlSurface::client()`. The iterator holds the instance list's mutex while it lives, so consume it in place. That mutex is neither of the tool's own two (grab, state), so calling `client_tools` from inside a `TabletToolTarget` callback is safe.
- Tool grabs mirror the pointer's (`input/tablet/tool/{mod,grab}.rs`): `TabletToolHandle::{has_grab(serial), is_grabbed(), grab_start_data(), with_grab(..), set_grab(data, grab, time, serial, focus), unset_grab(data, serial, time)}`. `tool::GrabStartData { focus: Option<(ToolFocus, Point)>, trigger: GrabTrigger::{Proximity, Tip, Button(u32)}, location }`. A tip down installs the implicit `DownGrab`, keyed on the `DownEvent`'s serial (the one the client reads in `zwp_tablet_tool_v2.down`) with the tool's focus as start focus; it ends on up or proximity-out and pins tool focus to that surface meanwhile.
- **No client request validates against a tool.** smithay's `wl_data_device.start_drag` handler (`wayland/selection/data_device/device.rs`) checks `pointer.has_grab(serial)`, then `touch.has_grab(serial)`, and denies otherwise, before `dnd_requested` ever runs, so a drag citing a tablet serial passes only if the pointer grab carries that same serial, and then replaces whatever grab that is. xdg move/resize validation is driftwm's own (`check_grab` in `src/handlers/xdg_shell.rs`), as is the popup-grab serial check. driftwm lends the tip's serial only to a press forwarded to a client (`forward_serial` in `on_pointer_button`), so all three accept a tablet client while a binding's grab stays out of reach.
- `DnDGrab<D, S, F>` (`input/dnd/grab.rs`) is generic over its source: `S` is `WlDataSource`, or `WlSurface` for a drag with no source. Those are the only `dnd::Source` impls without the `xwayland` feature. Its pointer `motion` hands `wl_pointer` its `ptr_focus()`, which is `None` without smithay's `xwayland` feature (driftwm builds without it), so the drag's first motion sends the origin client a `wl_pointer.leave`; the `focus` argument goes to `wl_data_device` as the drop target. The release unsets it with `restore_focus`, which re-sends a motion to `pending_focus`, the `focus` last handed to `PointerHandle::motion`, so the drop target gets a `wl_pointer` enter.

### Touch (`FrameMarker`, rev `0eee9828`)

`TouchTarget` and `TouchGrab` methods lost their `seq: Serial` parameter. `frame` and `cancel` carry a `FrameMarker` instead, and a target implements `last_frame(&self, seat, data) -> Option<FrameMarker>` so `TouchHandle` can send one `frame`/`cancel` per client rather than per slot (`WlSurface` answers from `client_compositor_state(client).last_touch_frame()`; `FocusTarget` forwards). `TouchInnerHandle::set_grab(handler, data, serial, grab)` takes an ordinary serial — smithay's `DefaultGrab` passes the down event's; driftwm's gesture grab mints one with `SERIAL_COUNTER`.

### Touch slots (rev `0eee9828`)

- **The libinput backend's `TouchSlot` is libinput's per-device slot** (`TouchEventSlot::slot`, `backend/libinput/mod.rs`), never `seat_slot()`: two touchscreens' first fingers both arrive as slot 0. A single-touch device's slot is `None`. Build one with `TouchSlot::from(Option<u32>)`; the field is private, and `i32::from(slot)` reads it back (`-1` for `None`).
- **`TouchHandle` keys its touch points by slot alone** (`TouchInternal::focus`, `input/touch/mod.rs`): a `down` on a live slot overwrites that point's focus and location, and an `up` or `motion` for an unknown slot does nothing. driftwm hands every downstream consumer a seat-wide slot instead (`TouchState::claim_seat_slot` and its siblings in `src/input/touch.rs`).
- **The winit backend posts a `TouchCancel` after every lift**: a touch release arrives as motion + `TouchUp`, then winit's `PointerLeft` for the finger becomes a cancel naming the same id (`backend/winit/mod.rs`).
- **libinput (1.30.3) cancels every touching slot before a device goes**: on unplug and on `libinput_suspend` alike it posts one `TOUCH_CANCEL` per touching slot, then a frame, then `DEVICE_REMOVED` (`fallback_return_to_neutral_state` in `evdev-fallback.c`). A finger still down when a device is re-added posts nothing at all until it lifts and lands again.

### Touch drag-and-drop (rev `0eee9828`)

- **Admission is the serial alone.** `wl_data_device.start_drag` (`wayland/selection/data_device/device.rs`) admits a touch drag when `touch.has_grab(serial)`, an equality test against the serial `set_grab` stored (`input/touch/mod.rs`), and then calls `dnd_requested` with `GrabType::Touch`. It checks neither the start slot, nor how many fingers are down, nor whether the client is the grab's focus. A grab keeps its serial for its whole life, so a serial cited after its finger lifted still matches.
- **The focus argument of `TouchHandle::motion` is the drop target.** `TouchInternal::motion` ignores it and delivers to the slot's stored focus; only `DnDGrab`'s touch `motion` (`input/dnd/grab.rs`) reads it, handing it to `update_focus`, which enters, moves over or leaves a `wl_data_device` target and sends `location - origin` as the surface-local point. With `None` nothing is ever entered, and the lift finds no target.
- **The touch `DnDGrab` follows its start slot only.** `motion` and `up` of any other slot return at once, and `down` swallows every new finger, so a finger landing mid-drag reaches nobody. Its own finger's motion still goes to the origin through the inner handle (`touch_focus()` is `None` without the `xwayland` feature, and the stored focus wins anyway), so the origin keeps getting `wl_touch.motion`.
- **The drag's own lift never reaches the origin.** `up` for the start slot sets `should_drop` and unsets the grab without `handle.up`: the origin gets no `wl_touch.up`, and `TouchInternal` keeps the slot focused on the origin until another `up`, a `down` on that slot, or a `cancel` that reaches it. A `cancel` reaches only the slots not yet settled by a `frame`, and clears the focus of each one it reaches.
- **`dropped` and `cancelled` run under the handle's grab mutex.** `unset` runs `drop` or `cancel`, which call `DndGrabHandler::dropped` / `cancelled`, and `unset` runs from inside a grab callback (the lift, `cancel`, a replacing `set_grab`) or from `unset_grab`, all with the touch handle's (for a pointer drag, the pointer's) grab mutex locked; the handle's state mutex (focus, location) is a separate one and is not held there. `TouchHandle::run_grab_with_inner_handle` runs `unset` too, still under the grab mutex, when the grab's start focus is no longer alive: every `down`, `up`, `motion`, `frame`, `cancel`, `shape` and `orientation` on the handle goes through it and checks first. A touch drag inherits its start focus with the start data of the grab it replaces: the surface under the sequence's first finger, which need not be the origin `start_drag` names. The drag ends on the next touch event after that surface dies. Nothing they call may take the grab mutex again: no `is_grabbed`, `has_grab`, `with_grab`, `grab_start_data`, `set_grab`, `unset_grab`, and no event call (`down`, `up`, `motion`, `frame`, `cancel`, `shape`, `orientation`) on that handle.


### MemoryRenderBuffer
Source: `src/backend/renderer/element/memory.rs`
```rust
// Create from pixel data:
let buffer = MemoryRenderBuffer::from_slice(
    &pixels_rgba,          // &[u8]
    Fourcc::Abgr8888,      // format (xcursor pixels_rgba is ABGR)
    (width, height),       // impl Into<Size<i32, Buffer>>
    1,                     // scale
    Transform::Normal,
    None,                  // opaque_regions
);

// Create render element:
let elem = MemoryRenderBufferRenderElement::from_buffer(
    renderer,              // &mut R where R: ImportMem
    location,              // impl Into<Point<f64, Physical>> — PHYSICAL coords!
    &buffer,
    None,                  // alpha: Option<f32>
    None,                  // src: Option<Rectangle<f64, Logical>>
    None,                  // size: Option<Size<i32, Logical>>
    Kind::Cursor,          // Kind enum
)?;
```
- `#[derive(Debug, Clone)] struct MemoryRenderBuffer { id: Id, inner: Arc<Mutex<..>> }`: no size accessor and no `PartialEq`. Its bytes are reachable only through `render()`, whose `RenderContext` has `resize` and `draw(|pixels: &mut [u8]| ..)`.
- `from_buffer` gives the element the buffer's own `id`, so every clone of one buffer yields the same element `Id`, and a buffer built afresh (`from_slice`) yields a new one. A test can tell a redrawn picture from a kept one by comparing the `Id` of an element made from each (`Element::id`). `Id` equality on these is `Arc::ptr_eq`; the number inside is recycled when the last clone drops, so hold the old `Id` while comparing.

### SolidColorRenderElement
Source: `src/backend/renderer/element/solid.rs` (rev `0eee9828`)
```rust
let elem = SolidColorRenderElement::new(
    id,                    // impl Into<Id>; Id::new() mints one
    geometry,              // Rectangle<i32, Physical>: device px, no scale applied
    commit,                // impl Into<CommitCounter>
    color,                 // impl Into<Color32F>: drawn AS GIVEN, so premultiply it
    Kind::Unspecified,
);
```
- No buffer, no texture, any renderer: `draw` is `frame.draw_solid(dst, damage,
  color)`, which GLES blends with `ONE, ONE_MINUS_SRC_ALPHA`, hence premultiplied.
  `from_buffer(&SolidColorBuffer, loc, scale, alpha, kind)` multiplies every
  channel by `alpha`; `new` does not touch the colour.
- Opaque region: the whole rect when `color.is_opaque()` (`a == 1.0`), else
  none. `alpha()` is `color.a()`; `underlying_storage` is
  `UnderlyingStorage::SolidColor(color)`.
- The damage tracker (`damage/mod.rs`, `ElementInstanceState::matches`) compares
  an element's src, geometry, transform, alpha, z-index and
  `is_framebuffer_effect` with the last frame's, and its commit through
  `damage_since` (the default damages the whole geometry when the commit
  differs). It never compares the colour: recoloured under a kept id and commit
  at the same alpha, nothing repaints, so mint a new id (or bump the commit).
  Moved under a kept id, the old and the new geometry are damaged by themselves.
- `Color32F`: `new(r, g, b, a)`, `BLACK`, `TRANSPARENT`, `From<[f32; 4]>`,
  `Mul<f32>` (every channel).

### render_output (space version)
Source: `src/desktop/space/mod.rs`
```rust
pub fn render_output<R, C, E, S>(
    output: &Output,
    renderer: &mut R,
    framebuffer: &mut R::Framebuffer<'_>,
    alpha: f32,
    age: usize,
    spaces: S,
    custom_elements: &[C],    // C: RenderElement<R> — rendered ON TOP of space
    damage_tracker: &mut OutputDamageTracker,
    clear_color: impl Into<Color32F>,
) -> Result<RenderOutputResult, OutputDamageTrackerError<R::Error>>
```

## Popup System

### PopupSurface
Source: `src/wayland/shell/xdg/mod.rs`
```rust
impl PopupSurface {
    pub fn send_configure(&self) -> Result<Serial, PopupConfigureError>;
    pub fn send_repositioned(&self, token: u32) -> Serial;
    pub fn with_pending_state<F, T>(&self, f: F) -> T
    where F: FnOnce(&mut PopupState) -> T;
}
```
**Must call `send_configure()` in `new_popup`** — client won't commit until it receives this.
Set geometry first: `surface.with_pending_state(|s| s.geometry = positioner.get_geometry())`.

### PopupManager
Source: `src/desktop/wayland/popup/manager.rs`
```rust
impl PopupManager {
    pub fn track_popup(&mut self, kind: PopupKind) -> Result<(), ...>;
    pub fn commit(&mut self, surface: &WlSurface);  // call in CompositorHandler::commit()
    pub fn cleanup(&mut self);                 // call each frame
    // Static — used internally by Window::render_elements()
    pub fn popups_for_surface(surface: &WlSurface)
        -> impl Iterator<Item = (PopupKind, Point<i32, Logical>)>;
}
```

### Popup Rendering Flow
`render_output()` → `Window::render_elements()` → `PopupManager::popups_for_surface()` →
`render_elements_from_surface_tree()` per popup. Automatic there, but driftwm doesn't call it: it renders popups itself in
`src/render/{window,layers,capture}.rs`, from `popups_for_surface()`.

### The positioner's constraint arithmetic is plain i32
`PositionerState::get_unconstrained_geometry(target)` and its `compute_offsets` (`src/wayland/shell/xdg/mod.rs`)
subtract and add the target rect's and the popup's `loc` and `size` as plain `i32`. The target must
therefore be parent-relative and clamped (`rel_i32`) before it is handed over: a visible rect taken
from a parent far off screen overflows there (a panic in debug).

### Never track_popup in WlrLayerShellHandler::new_popup
The protocol flow for a popup on a layer surface is `xdg_surface.get_popup(None, positioner)` then
`zwlr_layer_surface_v1.get_popup(xdg_popup)`. The first call fires `XdgShellHandler::new_popup` with
`parent = None`, and `track_popup` queues a parentless popup into `unmapped_popups`; the popup's
first commit drains that entry and inserts it into the popup tree (the parent is set by then).
Calling `track_popup` again from the layer handler inserts a second tree node — `PopupTree::insert`
never dedupes — and `popups_for_surface` then yields the popup twice, so it renders twice
(double-alpha on translucent pixels, doubled per-popup render work). The layer handler should only
`unconstrain_popup`; the xdg-path unmapped entry handles tracking. `find_popup` searches
`unmapped_popups` too, so the popup is resolvable in the pre-commit window.

### Bounding boxes: `bbox()` vs `bbox_with_popups()`
`Window::bbox()` / `LayerSurface::bbox()` cover the toplevel and its subsurfaces but **not** popups;
the `_with_popups` variants merge in every popup from `PopupManager::popups_for_surface`.
`SpaceElement::bbox` for `Window` is `bbox_with_popups()` — `Space` never used the popup-less box
(source: `src/desktop/space/wayland/window.rs`). `Window::send_frame` and `LayerSurface::send_frame`
both send frame callbacks to popup surface trees too, so throttling decisions keyed on a popup-less
bbox starve visible popups.

`smithay::desktop::utils::bbox_from_surface_tree(&root, loc) -> Rectangle<i32, Logical>` is the
same popup-less box for any surface tree (root plus subsurfaces, from each surface's
`RendererSurfaceState` view, so 0x0 before a buffer), at `loc`; it needs no `Window`. driftwm's
`Window::bbox` is clippy-banned, so the sharp scale's texture guard measures with this.

### Input-region hit-testing: `is_in_input_region` vs `surface_under`
`SpaceElement::is_in_input_region` for `Window` is literally
`self.surface_under(*point, WindowSurfaceType::ALL).is_some()`
(source: `src/desktop/space/wayland/window.rs`) — the "cheap predicate" and the "full lookup" are the
same traversal, so a bbox test in front of it is the only actual early-out.

`WindowSurfaceType::ALL` = `TOPLEVEL | SUBSURFACE | POPUP`, and `Window::surface_under` tests
**popups first** (in `PopupManager::popups_for_surface` order, each offset by
`geometry().loc + location - popup.geometry().loc`) before descending the toplevel's surface tree.

Per-surface, `contains_point` (`src/desktop/wayland/utils.rs`) rejects points outside the buffer
rect, then returns `true` when `input_region.is_none()` — **a surface that declares no input region
is input across its whole buffer**. A CSD client's shadow margin is usually exactly that, so it
hit-tests as content, not as empty space.

`Window::bbox()` is a commit-time cache: `on_commit` recomputes it from the surface tree, and
driftwm only calls `on_commit` for non-sync-subsurface commits (`src/handlers/compositor.rs`). The
popup half of `bbox_with_popups()` is computed live. So the box and `surface_under` can disagree
transiently — treat the bbox as a conservative filter, not as an equivalent test.

## Selection / Clipboard

### Cross-app clipboard
Source: `src/wayland/selection/data_device/mod.rs`
```rust
pub fn set_data_device_focus<D>(dh: &DisplayHandle, seat: &Seat<D>, client: Option<Client>)
where D: SeatHandler + DataDeviceHandler + 'static;
```
Sends `wl_data_device.selection` to newly focused client. Call in `SeatHandler::focus_changed()`.

### Primary selection (middle-click paste)
Source: `src/wayland/selection/primary_selection/mod.rs`
```rust
pub fn set_primary_focus<D>(dh: &DisplayHandle, seat: &Seat<D>, client: Option<Client>)
where D: SeatHandler + PrimarySelectionHandler + 'static;
```
Same pattern — call alongside `set_data_device_focus`.

### Usage in focus_changed
```rust
fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Self::KeyboardFocus>) {
    let dh = &self.display_handle;
    let client = focused.and_then(|f| dh.get_client(f.0.id()).ok());
    set_data_device_focus(dh, seat, client.clone());
    set_primary_focus(dh, seat, client);
}
```

## xdg-activation (`src/wayland/xdg_activation/`)

Startup-notification / focus-request tokens. `XdgActivationState` owns a
`HashMap<XdgActivationToken, XdgActivationTokenData>`. `XdgActivationToken` is a
newtype over a random 32-char alphanumeric `String` (`Deref<Target = str>`,
`as_str()`, `From<String>`).

```rust
// Compositor-minted token, no client association. Does NOT call token_created.
// Returns refs borrowed from the &mut XdgActivationState.
pub fn create_external_token(
    &mut self,
    data: impl Into<Option<XdgActivationTokenData>>,
) -> (&XdgActivationToken, &XdgActivationTokenData);

pub fn remove_token(&mut self, token: &XdgActivationToken) -> bool;
pub fn data_for_token(&self, token: &XdgActivationToken) -> Option<&XdgActivationTokenData>;
pub fn retain_tokens<F: FnMut(&XdgActivationToken, &XdgActivationTokenData) -> bool>(&mut self, f: F);
```

`XdgActivationTokenData` fields: `client_id`, `serial: Option<(Serial, WlSeat)>`
(the input serial — `None` for a compositor-minted or spontaneous token),
`app_id`, `surface` (the *requesting* surface, not the one to activate),
`timestamp: Instant`, and `user_data: Arc<UserDataMap>`.

**Attaching custom data:** stamp `user_data` (an `Arc<UserDataMap>`) right after
minting via the returned data ref:
```rust
let (token, data) = state.create_external_token(None);
data.user_data.insert_if_missing_threadsafe(|| MyMarker(id)); // T: Send + Sync + 'static
let token = token.clone();
```
`UserDataMap::get::<T>()` returns `Option<&T>`; a value inserted with the
non-threadsafe `insert_if_missing` is only visible from the thread it was
inserted on (use `insert_if_missing_threadsafe` to be thread-agnostic).

**Round-trip:** on a client `xdg_activation_v1.activate { token, surface }`, the
dispatch looks up `known_tokens.get(&token).cloned()` and calls
`XdgActivationHandler::request_activation(token, token_data, surface)`. The
`token_data` is a *clone*, but `user_data` is an `Arc`, so a stamped marker is
visible there. An unknown token string is silently dropped (no handler call).
The token stays in the pool after `request_activation` until `remove_token` /
`retain_tokens`. `token_created` fires only for client-built tokens (the
`.commit()` path), never for `create_external_token`.

## xcursor Crate (0.3)

```rust
let theme = xcursor::CursorTheme::load("default");  // respects XCURSOR_PATH
let path = theme.load_icon("default")?;              // -> PathBuf
let images = xcursor::parser::parse_xcursor(&std::fs::read(path)?)?;
// Image { width, height, xhot, yhot, pixels_rgba: Vec<u8>, pixels_argb: Vec<u8>, size, delay }
```

## DrmCompositor Mode Changes

### `DrmCompositor::use_mode(mode)` is safe with a page flip in flight
Source: `src/backend/drm/compositor/mod.rs` (`use_mode`), `src/backend/drm/surface/atomic.rs` (`AtomicDrmSurface::use_mode`); git checkout under `~/.cargo/git/checkouts/smithay-*/`.

`use_mode` does **not** modeset immediately:
1. `AtomicDrmSurface::use_mode` creates a mode property blob + a throwaway test buffer, submits a `TEST_ONLY` atomic commit to validate, and on success just stores the mode in the surface's `pending` state.
2. `DrmCompositor::use_mode` then resizes the swapchain to the new dimensions.
3. The **real** modeset lands with the next frame commit (`queue_frame` picks up the pending state, commits with `ALLOW_MODESET`).

So it never races an in-flight page flip — the kernel serializes atomic commits per CRTC, and the pending frame's fb holds its own reference. niri calls `use_mode` unconditionally at config-apply time with no deferral (`tty.rs`, `on_output_config_changed`) and only handles the `Err`. Deferring/queueing around `frames_pending` before calling it is unnecessary.

## InputBackend (synthetic input)

Source: `src/backend/input/mod.rs`, `src/backend/input/tablet.rs`.

`InputBackend` is **25 associated types and zero methods** — a pure type-level
description of what a backend can emit. It is declared `pub trait InputBackend:
Sized`, so it is never object-safe: backends are selected with a type parameter
(`process_input_event::<I>`), never a `dyn`. Implementing it costs nothing but
the event types you actually produce:

- **`pub enum UnusedEvent {}`** is uninhabited and carries a blanket impl of
  *every* event trait (each method is `match *self {}`). Any associated type you
  don't emit is `= UnusedEvent` with no code written. `SpecialEvent` has no trait
  bound at all.
- **`Device: PartialEq + Eq + Hash`** — `id() -> String`, `name() -> String`,
  `has_capability(DeviceCapability) -> bool`, `usb_id() -> Option<(u32, u32)>`,
  `syspath() -> Option<PathBuf>`. `DeviceCapability` is `Copy + Eq` but **not
  `Hash`**, so a device holding a capability list can't derive `Hash` — hash the
  id instead.
- **`Event<B>::time()` returns an `InputTime`**: a `u64` of MICROseconds with an
  undefined base (`backend/input/mod.rs`), `Copy + Eq + Hash`, with no ordering
  and no arithmetic. `from_millis(u32)` stores the value times 1000,
  `from_micros(u64)` stores it as is, `millis() -> u32` is `(us / 1000) as u32`
  (it truncates, wrapping at 2^32 ms), `micros() -> u64` reads it back, and
  `now()` is the monotonic clock at millisecond granularity. Every `wl_pointer`,
  `wl_keyboard`, `wl_touch` and gesture event goes out with `millis()`;
  `relative_motion` goes out with `micros()`. driftwm's `monotonic_time()`
  (`src/input/mod.rs`) builds one from the monotonic clock to the microsecond,
  because `InputTime::now()` would zero the sub-millisecond digits of a
  `relative_motion` driftwm synthesises beside a device motion. `device()`
  returns `B::Device` **by value**, so the device type is usually `Clone`.
- Marker traits over shared supertraits: `PointerMotionAbsoluteEvent<B>` and
  `TouchDownEvent<B>` add nothing to `AbsolutePositionEvent<B>` (`x`, `y`,
  `x_transformed(width)`, `y_transformed(height)`, plus provided `position` /
  `position_transformed`) and `TouchEvent<B>` (`slot() -> TouchSlot`) — impl the
  supertrait, then `impl Marker for T {}`.
- `PointerButtonEvent<B>` needs only `button_code() -> u32` and
  `state() -> ButtonState`; `button() -> Option<MouseButton>` is provided.
- `InputEvent<B>` derives `Debug`, which bounds on `B: Debug` — a backend that
  isn't `Debug` still works, its events just can't be printed.

driftwm's synthetic backend for tests lives in `src/tests/input_backend.rs`.

## libinput source and calloop `EventSource` (rev `0eee9828`, calloop 0.14.5)

Source: smithay `src/backend/libinput/mod.rs` (`impl EventSource for
LibinputInputBackend`, ~line 707); calloop `src/sources/mod.rs`.

- `LibinputInputBackend`'s `process_events` ignores `readiness`, does nothing
  unless `token` is its own, calls `context.dispatch()?` **once**, then pops
  every queued libinput event (`for event in &mut self.context`, which is
  `libinput_get_event` only, no I/O) and calls the callback once per event. It
  returns `Ok(PostAction::Continue)` unless `context.dispatch()` fails, whose
  `io::Error` it returns. Registered `Interest::READ`, `Mode::Level`;
  `reregister` takes `factory.token()` again, and calloop builds that factory
  as `TokenFactory::new(reg_token)` (sub-id cleared), so the token has the
  same value as at registration and one stored from an earlier
  `process_events` stays valid. Tablet-pad events fall to a silent `_ => {}`
  (~line 879); a `trace!` arm only catches sub-kinds smithay does not match,
  in practice the legacy `PointerEvent::Axis` that libinput 1.19+ posts beside
  the `Scroll*` events (`input` 0.10 with `libinput_1_19`). Event types
  `input` 0.10 does not know never reach smithay (its iterator skips them).
  Every switch toggle is delivered. `SpecialEvent` is `UnusedEvent`.
- The source sets `NEEDS_EXTRA_LIFECYCLE_EVENTS = true`. Its `before_sleep`
  peeks libinput's queue with `libinput_next_event_type` (no I/O) and, when
  something is queued, answers `Ok(Some((Readiness::EMPTY, token)))` with its own
  registration token; it answers `Ok(None)` for an empty queue and while it
  holds no token (before `register`, after `unregister`). `process_events`
  ignores readiness and acts on its own token, so that synthetic event
  dispatches the source exactly as an fd wake-up would. `LibinputBatches`
  (`src/backend/udev/input.rs`) does not forward the hook: calloop only ever calls the
  wrapper's own `before_sleep`, which resumes a call that used up its passes.
- Because the iterator pops libinput's queue while the callback runs, events
  libinput queues *during* handling (a send-events change) are delivered in
  the same readiness. A wrapper that collects first must pass again to keep
  that, and bound its passes: each pass's `dispatch()` also reads fresh fd
  data, so a device reporting faster than handling never lets it finish.
- **libinput (1.30) posts a removed device's synthetic releases and its
  `DeviceRemoved` within one `libinput_dispatch`, releases first**:
  `evdev_device_dispatch` handles a read's `-ENODEV` (a revoked fd: logind on
  a VT switch) by calling `evdev_device_remove` inline. So one drain holds
  both. An unplug differs: the kernel releases held keys itself
  (`input_disconnect_device`), and that release can land in an earlier drain
  than the removal.
- calloop `EventSource`: associated `Event`, `Metadata`, `Ret`,
  `Error: Into<Box<dyn Error + Sync + Send>>`;
  `process_events<F>(&mut self, Readiness, Token, F) -> Result<PostAction,
  Self::Error> where F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret`;
  `register`/`reregister(&mut self, &mut Poll, &mut TokenFactory)`,
  `unregister(&mut self, &mut Poll)`, all `-> calloop::Result<()>`; defaults:
  `const NEEDS_EXTRA_LIFECYCLE_EVENTS = false`, `before_sleep() ->
  calloop::Result<Option<(Readiness, Token)>>` (`Ok(None)`),
  `before_handle_events(&mut self, EventIterator<'_>)` (no-op). calloop's own
  `impl EventSource for Box<T>` shows a full delegation. `Poll`, `Readiness`,
  `Token`, `TokenFactory`, `PostAction`, `EventIterator` are at the crate root.
- **Asking calloop for another turn**: with `NEEDS_EXTRA_LIFECYCLE_EVENTS =
  true`, `before_sleep` runs every loop iteration; returning
  `Ok(Some((readiness, token)))` makes calloop poll with a zero timeout and
  dispatch that synthetic event first (`loop_logic.rs` ~445-512), after the
  other sources and the `run` closure have had their turn. The token must be
  one the source accepts: for the libinput source, the token poll delivered
  to `process_events`. `LibinputBatches` (`src/backend/udev/input.rs`) uses this.
  The synthetic event is dispatched in the same iteration: calloop's early
  return for an interrupted zero-timeout poll cannot fire (polling's
  `Poller::wait` retries `EINTR` itself); if it did, the event would stay
  queued for the next dispatch, without the zero timeout. `before_sleep` runs
  once per entry in calloop's lifecycle list, and each reregister adds
  another entry (`sources/mod.rs` ~355), so it can run more than once in one
  dispatch; a `take()` makes every call after the first answer `None`.
- **Telling relative from absolute pointers**, in this order: no
  `DeviceCapability::Pointer` is not a pointer (tablet tools have acceleration
  config but no pointer capability); `config_calibration_has_matrix()` is
  absolute, even with acceleration (`evdev-fallback.c` gives a calibration
  matrix exactly when the device has ABS_X and ABS_Y, and such a device can
  post absolute motion; touchpads never have one); `config_accel_is_available()`
  is relative (`evdev.c` sets up acceleration for a pointer exactly when it
  has REL_X and REL_Y, `evdev-mt-touchpad.c` always for a touchpad); a pointer
  with neither never moves. libinput gives the pointer capability to a
  keyboard node with REL_WHEEL or REL_HWHEEL (many consumer-control nodes).
- **Devices present at startup wait for fd activity**: libinput queues
  `DeviceAdded` at `udev_assign_seat` (and at `resume`) without making its fd
  readable, so they are not delivered until input, a hotplug or a libinput
  timer wakes it. Before its first readiness nothing outside smithay can name
  the token (the wrapper learns it from `process_events`), so only the
  source's own `before_sleep` could dispatch the startup devices, and
  `LibinputBatches` does not forward that hook.
  Iterating the `Libinput` context pops the queue without I/O (`dispatch()`
  would read device fds and consume real input), so the startup devices need a
  manual pop-only drain. What else can be queued at device creation: a reliable
  closed lid's and a tablet-mode switch's initial `SwitchToggle`, and a
  totem's initial proximity and tip. At `resume` the queue can also hold the
  suspend's synthetic releases and touch cancels, so a drain there would drop
  events the held-press logic needs. Startup devices bypass smithay's "New
  device" log line, so the drain logs its own.
- `input` 0.10 `Device` equality compares the raw `libinput_device` pointer,
  so the device of an event and of its `DeviceRemoved` compare equal. The crate
  has no safe peek at libinput's queue; smithay's `before_sleep` calls
  `libinput::ffi::libinput_next_event_type` for it.

### calloop timers (0.14.5, `src/sys.rs` `Poll::poll`)

- `Timer::from_deadline(instant)` registers in the loop's timer wheel at
  insertion. Each `dispatch` shortens its poll timeout to the nearest deadline,
  then, after the poll, fires every timer whose deadline is at or before
  `Instant::now()`. A deadline already past fires on the next dispatch, even
  with a zero timeout (`Timer::immediate()` is `from_deadline(now)`).
- The wall clock decides, never a time the compositor passes around: the
  fixture's settle clock runs an hour ahead so a timer it arms never fires by
  itself, and a test that needs one to fire sets that clock in the past.
- `LoopHandle::remove(token)` drops a timer not yet fired; the callback
  returning `TimeoutAction::Drop` drops a fired one, so a stored token is stale
  once its callback has run.

### Listening sockets and source errors (rev `0eee9828`, wayland-server 0.31.13, calloop 0.14.5)

- smithay's `wayland::socket::ListeningSocketSource` is a
  `Generic<ListeningSocket>` (`Interest::READ`, `Mode::Level`) whose
  `process_events` runs `while let Some(client) = socket.accept()? { .. }`, so
  every accept error but `WouldBlock` (EMFILE included) leaves
  `process_events` as an `Err`. Its only constructors, `new_auto()`
  (`wayland-1` to `wayland-32`) and `with_name(name)`, bind under
  `$XDG_RUNTIME_DIR`; it cannot wrap a socket bound elsewhere. driftwm uses its
  own source instead (`src/listener.rs`).
- `wayland_server::ListeningSocket` (`smithay::reexports::wayland_server`):
  `bind(name)`, `bind_auto(basename, range)` and `bind_absolute(PathBuf)`, all
  `-> Result<Self, BindError>`; `accept(&self) ->
  io::Result<Option<UnixStream>>` (`WouldBlock` is `Ok(None)`);
  `socket_name() -> Option<&OsStr>`, `Some` only from `bind` / `bind_auto`. It
  is `AsFd`, so it goes into a `Generic` as is. Dropped, it removes the socket
  and its `.lock` file.
- calloop wraps a source's `Err` (for a `Generic`, its callback's) in
  `Error::OtherError` (`sources/mod.rs` ~330) and `dispatch` returns it with
  `?` (`loop_logic.rs` ~527), skipping that dispatch's remaining events;
  `EventLoop::run` returns it at once, and `main` then ends the session.
- `PostAction::Disable` unregisters the source once its callback returns;
  `LoopHandle::enable(&token)` registers it again, but not from that source's
  own callback (its dispatcher is borrowed): a timer's callback can. A callback
  is never handed its own `RegistrationToken`: share it through an
  `Rc<Cell<Option<_>>>` filled once `insert_source` returns.

## Gotchas

### Compositor / Protocol Essentials

- **Must call `on_commit_buffer_handler::<DriftWm>(surface)`** in `CompositorHandler::commit()` — NOT done by the dispatch delegation. Without it, `RendererSurfaceState` is never populated, `surface_view` stays None, `bbox_from_surface_tree()` returns 0x0, windows invisible.
- **Must call `output.create_global::<DriftWm>(&display_handle)`** — `space.map_output()` is internal only; clients need a `wl_output` global to see monitors.
- **`ToplevelSurface::send_configure()`** must be called once before the client can render — clients won't attach a buffer until they receive an initial configure. driftwm sends it on the first commit (`src/handlers/compositor.rs`), not in `new_toplevel`.
- **`PopupSurface::send_configure()`** must be called in `new_popup` — same as toplevels. Also set geometry from positioner: `surface.with_pending_state(|s| s.geometry = positioner.get_geometry())`.
- **Cross-app clipboard requires `set_data_device_focus` + `set_primary_focus`** in `SeatHandler::focus_changed()`. Without this, newly focused clients don't receive `wl_data_device.selection` events and can't paste from other apps. Extract client via `dh.get_client(surface.id()).ok()`.

- **`TextInputActivation` (`wayland/text_input/mod.rs`) has `activated(&mut self, content_type)` and `deactivated(&mut self)`, both with default bodies**, but the trait must be implemented: `Dispatch2<ZwpTextInputV3, D> for TextInputUserData` is bounded on `D: TextInputActivation` (`text_input_handle.rs`). driftwm's empty impl is in `handlers/mod.rs`.

### Protocol Errors

- **`post_error` on an already-destroyed resource kills the client WITHOUT delivering `wl_display.error`.** `send_event` resolves the object argument, gets `Err(InvalidId)` because the destructor already removed it from the object map, and the send result is discarded ("errors are ignored, as the client will be killed anyway") — wayland-backend `rs/server_impl/client.rs`. The socket just EOFs, so client-side it is `WaylandError::Io`, and `Connection::protocol_error()` maps `Io(_) => None`. Tests must not assert on `protocol_error()` for these; the observable symptom is a bare `Broken pipe (os error 32)`.

### Backend

- **Winit backend needs `Transform::Flipped180`** on the output — EGL Y-axis is inverted relative to Wayland coordinates. Input must not treat it as a rotation, which is what `OutputState::render_only_transform` gates.
- **`Transform::Normal` for udev** — DRM handles orientation natively.
- **WAYLAND_DISPLAY must NOT be set before `winit::init()`** — winit connects to the parent compositor; setting our socket first causes a deadlock.
- **Backend on state** — the backend is stored as `backend: Option<Backend>` on DriftWm, with `Backend::Winit(Box<WinitGraphicsBackend<GlesRenderer>>)`. Timer closure uses take/put pattern to split borrows. Required for DmabufHandler to access renderer.
- **DMA-BUF v3 (`create_global`)** names no device, so Mesa and NVIDIA clients that get neither v4 feedback nor `wl_drm` render in software. Both backends create the global with feedback (`create_global_with_default_feedback`, built from the render node's `dev_id()`); winit falls back to v3 when the host's EGL display names no render node. `ImportDma::dmabuf_formats()` on GlesRenderer gets formats from EGL.
- Benign `EGL BAD_SURFACE` error on first frame is from `buffer_age()` before the surface is ready; `unwrap_or(0)` handles it.

- **This smithay rev depends on winit `=0.31.0-beta.4`** (exact, in smithay's `Cargo.toml`), so `Cargo.lock` cannot hold another beta and driftwm needs no pin of its own.
- **The winit backend is one virtual device** (`WinitVirtualDevice`, id `"winit"`) that reports keyboard, pointer, touch and gesture capabilities together, so nothing on the device tells a mouse from a touchpad. Pinch and hold gestures arrive (`WindowEvent::PinchGesture`, `HoldGesture`) with `fingers()` always 2; there are no swipe events (`GestureSwipe*Event = UnusedEvent`). `PointerAxisEvent::amount()` is `Some` on both axes for a pixel delta and `None` for a line delta, `amount_v120()` the reverse (`line * 120`); `source()` follows winit's own (wheel, finger, anything else continuous) instead of the delta kind. Event times come from `InputTime::now()`. driftwm re-derives the scroll source from the delta kind on the nested backend (`DriftWm::axis_source`, `src/input/pointer.rs`), since the virtual device's finger scrolls report both axes on every event and may never report a lift, which the finger paths would read as an axis stopping; and it does not hold a nested middle press back (`nested_input`, same file), since a touchpad's three-finger tap is what that hold-back waits to see become a swipe, and this device never sends one.
### Input / Keycodes

- **Don't add +8 to keycodes** from smithay input events — they're already XKB keycodes. Adding 8 double-offsets every key.
- **Mouse wheel vs trackpad scroll** — `PointerAxisEvent::amount()` is `Some(15.0)` per notch with libinput, so a wheel needs no fallback there; other backends may return `None` for a discrete wheel, where `amount_v120()` (120 = one notch) is the fallback: `event.amount(axis).or_else(|| event.amount_v120(axis).map(|v| v * 15.0 / 120.0))`.

- **Swapping a client's keymap without smithay knowing.** Public surface: `KeyboardHandle::client_keyboards(&Client) -> impl Iterator<Item = WlKeyboard>`, `KeymapFile::new(&xkb::Keymap)` + `KeymapFile::send(&WlKeyboard)`, `KeyboardTarget::modifiers(&self, seat, data, mods, serial)`, and `with_xkb_state(data, |ctx| ...)` whose `ctx.xkb().lock()` yields an `Xkb` with `unsafe fn keymap()/state()/context()` (the ref-count must not outlive the `Xkb`). Crate-private: `send_keymap` and `active_keymap`, smithay's own dedup of keymap events — the seat re-sends its keymap in `KeyboardInnerHandle::input` only when `active_keymap` differs, so a keymap sent behind its back stays on the client until the compositor sends the seat's back itself (`protocols::virtual_keyboard::restore_seat_keymap`). `KeymapFileId` is a 128-bit SipHash of the keymap text (`siphasher::sip128`), so two uploads of the same text dedupe.
- **`KeyboardHandle::inject_text_keysyms(data, &[Keysym], time: InputTime)`** builds a throwaway keymap (keycodes 9 to 255, so at most 247 keysyms), swaps the focused client onto it with a default (empty) modifier state, taps the keys and swaps back to the seat keymap and the real modifiers — the libei text path; press/release pairs only, no held modifiers.
- **When smithay sends `wl_keyboard.modifiers` (rev `0eee9828`).** `KeyboardHandle::input` updates the xkb state before the filter runs and sends modifiers only on the forward path (`input_forward`, with the key): the keymap first (plus its modifiers, only when the keymap id differs from the client's), then `key`, then `modifiers` when the key changed them, so the key goes out BEFORE the modifiers it causes (a comment in `forward()` claims the reverse; the code does not). `FilterResult::Intercept` returns `Some(_)` and sends nothing, so a bound key that changes the modifiers (Caps_Lock) needs `advertise_modifier_state(data)` afterwards; compare `modifier_state()` before and after to skip bound keys that change none. `update_xkb_state` (behind `set_xkb_config` / `set_keymap_from_string`) resets every lock and sends the keymap plus modifiers only when the keymap id (SipHash of the text) changed; it calls `led_state_changed` when the LEDs changed. `set_modifier_state` notifies nobody: no `modifiers` event and no `led_state_changed`. `with_xkb_state` does advertise a change made inside its callback. `input` is `input_from_source(KeyboardSource::MAIN, ..)`, which is `input_intercept` + `input_forward`; `input_intercept` returns `None` without running the filter when the key is not a transition (already held, or already released, by another `KeyboardSource`), and that `None` must not be passed to `input_forward`.
### Data Types / Borrow Patterns

- **DataMap::get_or_insert returns `&T` (immutable)** — wrap state in `RefCell` for mutation. Use `.borrow()` / `.replace()`.
- **`insert_if_missing_threadsafe` requires `Sync`** — `RefCell` is not `Sync`, use `Mutex` for data stored in smithay's `UserDataMap` (e.g. `AppliedWindowRule` on surface data_map).
- **`xdg_toplevel::ResizeEdge` is an enum, NOT bitflags** — use `(edge as u32) & bit` for component checks.
- **Resize position adjustment must be absolute, not incremental** — store `initial_window_location` in `ResizeState` and compute `new_loc = initial_loc + (initial_size - current_size)`. Incremental `loc += delta` causes cumulative drift.

### Focus / Grabs

- **Popup grabs need `KeyboardFocus: WaylandFocus + From<PopupKind>`** — `WlSurface` satisfies both by itself (`desktop/wayland/popup/mod.rs`). driftwm's focus type is the `FocusTarget(WlSurface)` newtype, whose own target impls add the pen mute and the frame bookkeeping, so it impls `From<PopupKind>`, `WaylandFocus`, `KeyboardTarget`, `PointerTarget`, `TouchTarget` and `TabletToolTarget` itself.
- **PopupKeyboardGrab/PopupPointerGrab** at `smithay::desktop::{PopupKeyboardGrab, PopupPointerGrab}`.
- **PopupUngrabStrategy** at `smithay::desktop::PopupUngrabStrategy`, NOT `smithay::wayland::shell::xdg`.
- **The pointer handle has two mutexes that matter for grabs: a grab mutex and a state mutex (focus, location, pressed buttons).** `PointerHandle::run_grab_with_inner_handle` holds the grab mutex for a whole grab callback, which covers every event method (`motion`, `relative_motion`, `button`, `axis`, `frame`, the gestures) and `unset`. `set_grab`, `unset_grab`, `has_grab`, `is_grabbed`, `grab_start_data` and `with_grab` take that same mutex, so none of them may be called from inside a grab callback or from `unset()`, nor may an event call on the handle (`motion`, `button`, ...). `current_location()`, `current_focus()` and `current_pressed()` take only the state mutex and are safe there. `Seat::get_pointer()` locks only the seat's own mutex, so it is safe inside `unset()` too. The `PointerTarget` callbacks the default grab drives (`enter`, `motion`, `leave`, `button`, ...) run under the state mutex, so `current_*` and event calls hang there. Do the side-effects in `button()` before `handle.unset_grab()`.
- **`unset()` is the one hook every end of a pointer grab passes through.** `PointerHandle::set_grab` calls the installed grab's `unset` before storing the new one (`input/pointer/mod.rs`), and so do `PointerHandle::unset_grab` and both `PointerInnerHandle::{set_grab, unset_grab}`; `run_grab_with_inner_handle` also calls it when it drops a grab whose start focus died. So a grab replaced by another, or torn down from outside (output unplug, session lock), never sees a release — state it set at start has to be undone in `unset`. Ordering trap: a grab constructor that writes shared state *before* `set_grab` has that write seen (and possibly undone) by the outgoing grab's `unset`; write it after the install.
- **The per-surface user-data mutex is not re-entrant either, and far more code takes it than the name suggests.** `compositor::with_states` locks it for the whole closure, and so do the many APIs built on it — `with_pointer_constraint` (via `with_constraint_data`), `Window::geometry`, `get_parent`, `send_configure`, `with_pending_state`. Re-entering it from another closure on the same surface hangs the compositor: no panic, no log, 0% CPU, every thread in `__futex_wait`. Smithay's own `pointer_constraints::commit_hook` hits the same trap — its comment records the bug biting upstream. See `caveats.md` for the fix.
- **`with_pointer_constraint(surface, pointer, |c: Option<PointerConstraintRef<'_, D>>| ...) -> T`** hands the closure `None` both when the surface carries no constraint data at all and when it has data but no entry for this pointer. `PointerConstraintRef<'_, D>` derefs to `PointerConstraint`, an `enum { Confined(ConfinedPointer), Locked(LockedPointer) }` with `is_active(&self) -> bool` and `region(&self) -> Option<&RegionAttributes>`. `activate(&self)` and `deactivate(self)` are both idempotent — an `AtomicBool::swap` sends `locked`/`confined` or `unlocked`/`unconfined` only on the edge, and a real deactivation additionally does `remove_entry` when the constraint's lifetime is `Oneshot`. `RegionAttributes { pub rects: Vec<(RectangleKind, Rectangle<i32, Logical>)> }` is `Clone + Debug + Default` but not `PartialEq`, and offers `contains(point)`. driftwm reaches all of it through `src/input/constraint.rs`.
- **`LayerMap` guard (MutexGuard) must be dropped before calling `keyboard.set_focus()`** — `set_focus` triggers `SeatHandler::focus_changed()` which may need `&mut self`.
- **Layer surface exclusive focus must be guarded** — only grab keyboard focus when it's not already on this surface. Otherwise every commit from an Exclusive layer surface steals focus back.
- **`TouchHandle::is_grabbed()` is true after any `down()`, and `grab_start_data()` is no better** — smithay's touch `DefaultGrab::down` (`input/touch/grab.rs`) installs its own `TouchDownGrab` unconditionally, so `is_grabbed()` can't distinguish "the compositor set a grab" from "a finger is down". `grab_start_data()` is the same tautology under another name: `set_grab` stores *every* grab in the handle's grab slot (`input/touch/mod.rs`) and `grab_start_data()` returns `Some` whenever one is installed, so it is `Some` after any `down()` too — it reports the start data of whichever grab is installed, not who installed it. Nothing on `TouchHandle` answers the question; assert on the compositor's own grab bookkeeping instead.
- **`TouchHandle::frame` and `cancel` (rev `0eee9828`) warn and return when nothing reached `TouchInternal` since the last frame** (`frame called without prior events` / `cancel called without prior events`). Only what a grab forwards through `TouchInnerHandle` counts, so a compositor grab that swallows a whole frame — a pan, a held-back finger — leaves nothing pending and the libinput frame that follows would log at warn level on every gesture frame. driftwm gates every `touch.frame` on `TouchState::frame_owed`, set at the delivery point (`TouchTarget for FocusTarget`). `cancel` is not gated: a bare cancel (palm rejection, a lock with fingers down) logs once and revokes nothing, which is also what the per-slot marker check does for a settled slot.

- **`PointerConstraintRef::deactivate(self)` (rev `0eee9828`) takes no arguments and calls no handler.** `PointerConstraintsHandler::remove_constraint(&mut self, surface, pointer, ConstraintRemove)` is called separately, never with the surface's user-data lock held: `ConstraintRemove::Destroyed(PointerConstraint)` after a client destroys the constraint object (`pointer_constraints.rs`, outside the lock), and `ConstraintRemove::PointerLeave(Option<RegionAttributes>)` from the surface's `PointerTarget::leave`, which deactivates only a constraint that is ACTIVE inside the `with_pointer_constraint` closure and reports it after the closure returns. `remove_constraint`, `new_constraint` and `cursor_position_hint` are default no-ops, and driftwm leaves them so. `set_region`, `set_cursor_position_hint` and destroy find their constraint by object id, and a second constraint for the same surface and pointer is refused with `AlreadyConstrained` before `new_constraint` runs. smithay does not hold the surface's user-data lock while it calls `remove_constraint`.
- **`ClickGrab` follows a moving start focus** (`51dd62ee`, `c3a96c78`): while the pointer stays over the start surface, `motion` re-derives coordinates from the live focus; once it leaves, the last known location of that surface is used. `SeatHandler::click_grab()` / `touch_down_grab()` let a compositor substitute the implicit grabs.
- **A `wl_pointer` bound while the pointer is over the client's surface gets `enter` immediately** (`b5b5573c`); a late `wl_touch` gets `down`, a late tablet tool `proximity_in`/`down`. Fixture enter counts shift for objects bound after the cursor arrived.
- **`PointerHandle::relative_motion(data, focus, &RelativeMotionEvent)` (rev `0eee9828`) overwrites `pending_focus` with `focus`**, the focus `unset_grab` with restore re-sends a motion to, then calls the grab's `relative_motion`. `PointerInternal::relative_motion` ignores its `focus` argument and delivers to the current focus only, and sends nothing when there is none. `RelativeMotionEvent { delta, delta_unaccel: Point<f64, Logical>, time: InputTime }` goes out on the wire as `time.micros()`. `ClickGrab`, `PopupPointerGrab` and driftwm's `forward_pointer_grab_methods!` forward `relative_motion` to the handle.
- **Focus origins are absolute `Point<f64, Logical>`, and smithay subtracts in f64.** `PointerInternal::motion` (`input/pointer/mod.rs`) delivers `event.location - loc` for the `(focus, loc)` it is handed, and `TouchInternal` (`input/touch/mod.rs`) does `location -= *loc` the same way, so a canvas window's origin can go in as its absolute canvas point however far out it is; nothing there narrows to i32.
- **`Time<Monotonic>::as_millis()` is `(as_micros() / 1000) as u32`**, which wraps after about 50 days, so a millisecond value times 1000 is not a microsecond stamp; `as_micros()` is the plain `u64`. `InputTime::from_millis` stores the millisecond value times 1000.

### Trait Impls / Method Clashes

- **WlSurface protocol methods clash with trait methods** — `WlSurface::enter()` is the `wl_surface.enter(output)` protocol method. When delegating `KeyboardTarget::enter` etc. from a newtype, use fully-qualified syntax: `KT::<D>::enter(&self.0, ...)`.
- **TouchTarget has 7 methods, not 5** — `down`, `up`, `motion`, `frame`, `cancel` plus `shape` and `orientation`.

### Rendering

- **Custom shader background via `PixelShaderElement`** — `GlesRenderer::compile_custom_pixel_shader(src, &[UniformName])` compiles GLSL (auto-prepends `#version 100`). `PixelShaderElement::new(shader, area, opaque_regions, alpha, uniforms, kind)` creates a render element. Built-in varyings: `v_coords` (0-1), `size` (output pixels), `alpha`. Custom uniforms via `Uniform::new(name, value)`.
- **Every pushed custom uniform must be declared, with its type** — at draw time each `Uniform` in an element's list is looked up in the program's declared `UniformName`s (`gles/mod.rs` ~3001 for pixel shaders, ~3187 for texture shaders): an undeclared name fails the draw with `GlesError::UnknownUniform`, a value of the wrong type with `UniformTypeMismatch` (`gles/uniform.rs` ~273). Nothing is pushed per draw beyond the element's own list and GL keeps uniform values per program, so elements sharing one compiled program (every output's background, the canvas capture) must each carry every uniform, or one draws with another's last value.
- **`render_elements!` macro `<=` form** for concrete renderer: `render_elements! { pub Name<=GlesRenderer>; Variant=Type, }` — generates non-generic enum with `impl RenderElement<GlesRenderer>`. It also adds a hidden `_GenericCatcher(std::convert::Infallible)` variant (`element/mod.rs` ~825-838), so an exhaustive `match` names it too (`Self::_GenericCatcher(never) => match *never {}`), and a `From<Type>` impl per variant, so two variants can't share one field type: wrap one (a newtype) to tell them apart.
- **`space_render_elements()` is public** at `smithay::desktop::space::space_render_elements`. Returns `Vec<SpaceRenderElements<R, E>>`.
- **Element ordering in damage tracker**: first element = topmost (drawn last), last element = bottommost (drawn first). For background behind windows: use `damage_tracker.render_output()` directly with [cursor, space_elements, background] ordering.
- **`Element::opaque_regions()` and `damage_since()` must return ELEMENT-LOCAL coords** (relative to `geometry().loc`). `OutputDamageTracker` translates them by `element_loc = geometry(scale).loc` itself (`damage/mod.rs`: `region.loc += element_loc`). `geometry()` itself is absolute. Returning *absolute* opaque regions double-offsets them to `2 × geometry.loc` — the renderer then skips clearing under that phantom rect and nothing draws there, leaving unpainted holes (black live / uninitialized-magenta in a fresh capture buffer). A full-screen element at origin `(0,0)` hides this (local == absolute); elements at non-zero positions (e.g. tiled-bg chunks) expose it. The default `damage_since()` returns `Rectangle::from_size(geometry(scale).size)` at `(0,0)` — already local — so custom elements only need to fix `opaque_regions()`.
- **`gles::uniform` module is private** — types (`Uniform`, `UniformName`, `UniformType`) re-exported at `smithay::backend::renderer::gles::{Uniform, UniformName, UniformType}`.
- **`RescaleRenderElement`** at `smithay::backend::renderer::element::utils::RescaleRenderElement` — `from_element(elem, physical_origin, scale)` scales position+size. Used for zoom. Its `Element` impl (`element/utils/elements.rs` ~12-123) overrides `id`, `current_commit`, `src`, `geometry`, `transform`, `damage_since` (upscaled, `to_i32_up`), `opaque_regions` (upscaled, `to_i32_round`), `alpha`, `kind`, `is_framebuffer_effect`, and not `location`, which defaults to `geometry(scale).loc`; its `RenderElement` impl forwards `draw`, `underlying_storage` and `capture_framebuffer`. A wrapper that only moves an element mirrors that set and shifts `geometry` alone.
- **`OutputDamageTracker` clips opaque regions to the output, not to the element** (`damage/mod.rs` ~584-593: translated by `geometry(scale).loc`, then `intersection(output_geo)`). An element that reports a geometry smaller than its inner element's scaled rect must clip its own opaque regions, or it claims px it doesn't draw.
- **`Space::render_elements_for_region()`** — returns `Vec<WaylandSurfaceRenderElement<R>>` for an arbitrary rectangle. Positions offset by `-region.loc` (camera). Doesn't clip to output geometry — essential for zoom < 1.0.
- **No accessor for `GL_MAX_TEXTURE_SIZE`** (rev `0eee9828`) — `GlesRenderer` doesn't expose it, and `Capability` is only `Instancing`, `Blit`, `_10Bit`, `Renderbuffer`, `Fencing`, `ExportFence`, `Debug`. Ask the context: `renderer.with_context(|gl| unsafe { gl.GetIntegerv(ffi::MAX_TEXTURE_SIZE, &mut v) })`. Surfaceless llvmpipe answers 16384.
- **A y-inverted `GlesTexture` samples with `v' = 1 - v` (rev `0eee9828`).** `gles/mod.rs` (~2794) premultiplies the texture matrix by `[1,0,0, 0,-1,0, 0,1,1]` when `texture.0.y_inverted`: a flip of y plus a translation of 1 on y, so the coordinates stay inside 0..1. `GlesTexture::is_y_inverted()` (`gles/texture.rs`) and `WaylandSurfaceRenderElement::texture() -> &WaylandSurfaceTexture<R>` (`Texture(R::TextureId)` or `SolidColor(Color32F)`) expose it. It is false for shm imports and for offscreen textures (`create_buffer`), `import_memory(.., flipped)` stores `flipped`, and dmabuf/EGL imports take the buffer's own flag. A custom texture shader that samples such a texture itself compensates in its own matrix (`compute_uniforms`, `src/render/elements.rs`).
- **`Offscreen<GlesTexture>::create_buffer` past that limit returns `Ok`** — it calls `TexImage2D` without checking the GL error, so the oversized texture only fails at `bind` (`CheckFramebufferStatus`, `GlesError::FramebufferBindingError`). Size a bake before allocating it; an `ok()?` on the allocation catches nothing.
- **`import_memory` uploads without checking the GL error** (`gles/mod.rs`, `TexImage2D` then `BindTexture(0)`) — a memory buffer (`MemoryRenderBuffer`) wider or taller than the texture limit returns `Ok` with an incomplete texture, which samples opaque black. Bound the buffer before building it.
- **`wp_fractional_scale` keeps a surface's preferred scale in its `data_map`** (`wayland/fractional_scale/mod.rs`) — `with_fractional_scale(states, |s| ..)` reaches `FractionalScaleState`, whose `set_preferred_scale` stores the value whether or not the client bound an object (the event goes out only when one exists, and only when the value changed), and `preferred_scale()` reads it back. `get_fractional_scale` sends the stored value to the new object before `FractionalScaleHandler::new_fractional_scale` runs.

### Layer Shell

- **`WlrLayerShellHandler::new_layer_surface` takes `wlr_layer::LayerSurface` (protocol type), NOT `desktop::LayerSurface`** — wrap with `desktop::LayerSurface::new(surface, namespace)` before passing to `layer_map_for_output().map_layer()`.
- **Pointer must ALWAYS stay in canvas coords** — even when over a layer surface. `layer_surface_under()` returns an adjusted focus location so smithay computes correct surface-local coords.
- **The layer-shell validation `pre_commit_hook` is registered once per `wl_surface` and NEVER removed** (`wlr_layer/handlers.rs`, gated on `if initial`; smithay does not expose its `HookId`). Its error ladder, in order (`wlr_layer/mod.rs`), each posting on `role.surface` and returning: `InvalidSize` for `size.w == 0 && !anchor.anchored_horizontally()`, `InvalidSize` for the vertical twin, `InvalidExclusiveEdge` for an `exclusive_edge` outside `anchor`, then `InvalidSurfaceState` ("must ack the initial configure before attaching buffer") when `has_buffer && role.last_acked.is_none()`. `has_buffer` comes from `SurfaceAttributes::pending().buffer`: `NewBuffer` → true, `Removed` → false, `None` → `had_buffer_before` — and that one is a *different* `pending()`, `LayerSurfaceCachedState::pending().last_acked.is_some()`, not anything on `SurfaceAttributes`.
- **`zwlr_layer_surface_v1` destroy does not unregister that hook**, and `destroyed` (`wlr_layer/handlers.rs`) zeroes what it validates against — `LayerSurfaceAttributes::reset()` plus `*pending() = *current() = Default::default()` on `LayerSurfaceCachedState`. The hook starts with `if !role.surface.is_alive() { return; }` on the `ZwlrLayerSurfaceV1` stored in the role, so a later commit on that `wl_surface` skips the ladder while that role object is destroyed and posts nothing. The skip does not cover a `wl_surface` carrying two live roles (below) whose stale one is destroyed: `destroyed` then zeroes the state the live role's hook validates against, and the hook runs on it and posts on the live proxy. driftwm still neutralises such commits from an earlier hook (`handlers/compositor.rs` + `LayerDestroyedMarker`), which is what covers that case.
- **`destroyed` removes the entry from `known_layers` and drops the lock BEFORE calling `WlrLayerShellHandler::layer_destroyed`** — so `WlrLayerShellState::layer_surfaces()` (`impl DoubleEndedIterator<Item = LayerSurface>`, clones the list) sees only survivors from inside that callback. `PrivateSurfaceData::set_role` permits taking the *same* role twice (`compositor/tree.rs` errors only when the new role differs), so one `wl_surface` can carry two live `ZwlrLayerSurfaceV1` (a repeated `get_layer_surface` repoints `attributes.surface` at the newer one) — and since `LayerSurfaceAttributes.surface` is private, a compositor can't ask whether the role's object is alive to tell them apart.
- **`LayerSurfaceCachedState`'s `Cacheable::commit` is `*self`** and `CachedState::commit` never resets `pending` (`compositor/cache.rs`) — so anything written into `pending()` survives a commit *and* survives into the next role taken on that `wl_surface`. `get_layer_surface` only sets `pending().layer`; the `destroyed` wipe has already run by then.
- **A pre-commit-hook write to `LayerSurfaceCachedState::pending()` lands in `current()` too — and `current()` is the half that gets read.** `commit` is `*self` and `merge_into` is `*into = self` (`wlr_layer/mod.rs:189-197`), so the commit that follows the hook copies the poisoned `pending` wholesale over `current`. `LayerMap::arrange` reads `LayerSurface::cached_state()` (`desktop/wayland/layer.rs:309`) → `with_cached_state` → `f(guard.current())` (`wlr_layer/mod.rs:453-461`). Anything a hook forces in must therefore be undone in **both** halves; undoing only `pending()` passes tests only by accident of `arrange` refusing to configure before `initial_configure_sent`.
- **`DrmSyncobjState` reintroduces this crash on a different object unless the strip also drops the sync points.** Its pre-commit hook is registered at `wp_linux_drm_syncobj_manager_v1.get_surface` (`drm_syncobj/mod.rs`), i.e. *after* driftwm's `new_surface` hooks, so it sees the stripped buffer and posts `NoBuffer` ("acquire point without buffer") on a still-live `wp_linux_drm_syncobj_surface_v1`. On top of that, `RendererSurfaceState::update_buffer`'s `Removed` arm calls `reset()` and returns before signalling `release_point`, so the client's release fence would never fire for the stripped commit. driftwm's `discard_pending_sync_points` (`handlers/compositor.rs`) clears the pending acquire point and signals the pending release point on every neutralised commit; `merge_into` copies only when both are set, so `current()` is left untouched.

### Session Lock

- **The lock validation `pre_commit_hook` is registered *unconditionally* at `get_lock_surface`** (`session_lock/lock.rs`) — unlike layer shell's `if initial`, so a lock → unlock → lock cycle on the same `wl_surface` stacks a second hook. The `HookId` is discarded, so neither can be removed.
- **`ExtSessionLockSurfaceV1::destroyed` calls no `SessionLockHandler` method** (`session_lock/surface.rs`) — there is no per-role destroy seam to hook. It runs `LockSurfaceAttributes::reset()` (`server_pending`, `pending_configures`, `last_acked` all cleared) and zeroes both halves of `LockSurfaceCachedState`, while leaving `attributes.surface` pointing at the **dead proxy**. The hook (`session_lock/surface.rs`) begins with `if !role.surface.is_alive() { return; }` on that stored proxy, so a later commit while the role object is destroyed passes unchecked; only a live role whose state was zeroed behind its back (two roles on one `wl_surface`, below) runs the ladder on the empty state.
- **Its error ladder is asymmetric with layer shell's: the first check is unconditional.** After the liveness skip, `last_acked.is_none()` → `CommitBeforeFirstAck`, before anything is read about the buffer — so a bare `commit()` on a live role that has no ack (including one zeroed by a stale sibling's destroy) kills the client with no buffer involved at all. Then, on `SurfaceAttributes::pending().buffer`: `NewBuffer` whose logical size (viewport `dst` if set, else buffer size / scale / transform) differs from the acked `state.size` → `DimensionsMismatch`; **`Removed` → `NullBuffer` outright** — lock surfaces are not allowed to unmap, so the layer trick of neutralising a commit by forcing `Removed` is itself fatal here. `None` always passes (it falls through to `had_buffer_before`), and so does a `NewBuffer` whose `buffer_dimensions()` is `None`: the size comparison sits inside `if let Some(buf_size)`.
- **`pending_configures` empty *and* `last_acked` unset is reachable only through `destroyed`** — the invariant driftwm's `neutralise_orphaned_lock_commit` detects on. `send_configure` pushes onto `pending_configures` before the event goes out, and `ack_configure` retains only `serial > acked` while setting `last_acked = Some`, which then stays `Some`. So live-and-unacked still holds a pending configure, and live-and-acked holds the ack. A role the compositor never configured shows the same shape — hence the second, "we configured this" half of the gate.
- **A `wl_surface` can carry two live lock roles at once, and destroying the stale one resets the live one's state.** `give_role` succeeds when the role string *matches* (`compositor/tree.rs`), and the `DuplicateOutput` guard compares per-client `wl_output` *resources* (`session_lock/lock.rs`), so a client that binds `wl_output` twice can call `get_lock_surface` on the same `wl_surface` twice. The second call repoints `attributes.surface` and resets nothing; both `ExtSessionLockSurfaceV1`s stay live over one shared `LockSurfaceAttributes`. Destroying the *stale* proxy then runs `destroyed`'s reset while the current role is live and acked — producing the empty shape on a live role. Nothing downstream can tell them apart: `LockSurfaceAttributes::surface` is `pub(crate)`, `LockSurface`'s own handle is private, and `LockSurface::alive()` reports the `wl_surface`, not the role. driftwm's gate therefore latches that surface as orphaned; every commit after that also has its pending buffer taken, so a live lock surface freezes at its last frame (the buffer itself is still released, so the client doesn't stall on it) — which fails safe (session stays locked, nothing leaks, no client is killed) and needs a client-side protocol violation smithay declines to reject.
- **`get_lock_surface` re-takes cleanly on a `wl_surface` that already had the role.** `give_role` only errors on a *different* role, and the `AlreadyConstructed` check reads `SurfaceAttributes` `pending().buffer` and `current().buffer` — both `None` on a settled surface, since `RendererSurfaceState::update_buffer` takes the current one and `Cacheable::commit` takes the pending one. The re-take only repoints `attributes.surface`; it resets **nothing**, so anything written into `LockSurfaceAttributes` survives into the new role.
- **smithay sends its own initial configure after `SessionLockHandler::new_surface` returns** (`lock.rs`), but only if the handler left `server_pending` set to a state the role has not already been told. `get_pending_state` starts with `server_pending.take()?` and then drops it anyway when it equals `current_server_state()` — the last pending configure, else the last ack. So a handler that returns early without calling `with_pending_state` leaves the role live and permanently unconfigured, and so does one that re-requests the state a surviving ack already carries.
- **The same dedup makes a later re-configure (`with_pending_state` + `send_configure`) a no-op when the size is unchanged**: `with_pending_state` seeds `server_pending` from `current_server_state()`. But on a destroyed role, whose attributes `destroyed` reset, `send_configure` still pushes onto `pending_configures` (the event to the dead proxy is dropped: `send_event` returns `InvalidId`, ignored). That entry survives a re-take, so the new role's first configure compares equal and is never sent. Skip a destroyed role before re-configuring: driftwm's `LockRoleMarker::role_destroyed`.
- **`DrmSyncobjState` would reintroduce the kill on a different object**, exactly as for layer shell: its hook registers at `wp_linux_drm_syncobj_manager_v1.get_surface`, i.e. after driftwm's `new_surface` hooks, so it would find the stripped buffer and post `NoBuffer` on a still-live `wp_linux_drm_syncobj_surface_v1`. `neutralise_orphaned_lock_commit` ends with `discard_pending_sync_points`, as the layer branch does.

- **Lock ownership lives on `SessionLockManagerState` (rev `0eee9828`): `LockStatus { Unlocked, Locked(ExtSessionLockV1), Defunct }`.** `unlock_and_destroy` on any instance other than the one that locked posts `invalid_unlock` and never calls `SessionLockHandler::unlock`; `Defunct` is set when the locking client disconnects without unlocking (no `unlock` call either — re-locking is compositor policy). `LockSurface::ext_session_lock()` names the instance a surface was created on.
- **Dropping a `SessionLocker` sets a per-instance `done` flag as it sends `finished`.** From then on `get_lock_surface` on that instance still takes the role, registers the pre-commit hook and initialises `LockSurfaceAttributes`, but calls neither `new_surface` nor `send_configure`, and `ack_configure` on such a role never reaches the handler. driftwm therefore never sees a refused client's roles; on a `wl_surface` driftwm configured earlier, the neutraliser reads that fresh-but-unconfigured role as an orphan (see `a_declined_lock_role_on_a_surface_configured_before_stays_dark`).
### Buffers / `wl_buffer.release`

- **`with_buffer_contents(&WlBuffer, |ptr: *const u8, len: usize, data: BufferData| ..) -> Result<T, BufferAccessError>`** (`wayland/shm/mod.rs`, rev `0eee9828`) gives the whole pool: `len` is the pool's length and `data.offset`, `data.stride`, `data.width`, `data.height` and `data.format` place the picture in it. Anything but an shm buffer is `NotManaged`. A read behind the end of a file the client has shrunk gives zeros, then `BadMap`, and the client gets a protocol error. The guard panics when two calls are nested. The pool stays readable after the client destroyed the buffer and the pool, as long as the compositor holds the `Buffer`.
- **`Rectangle::<_, Logical>::to_buffer(scale, transform, area)` turns the other way than the renderer.** For `_90`, `transform_rect_in` gives `(h - y, x)`, while `build_texture_mat` samples `(y, w - x)`; the same with `_270` and the flipped quarter turns. `WaylandSurfaceRenderElement::src` uses `to_buffer`, so a viewport crop is placed the one way and its content drawn the other. To find the texel under a surface point: the crop from `to_buffer(scale, transform, ..)`, the point inside it with `transform.invert()`.
- **Release-on-*replace* happens in exactly one place, `SurfaceAttributes::merge_into`** (`compositor/handlers.rs`): replacing a pending buffer during the cache merge releases the displaced one unless it's the same `WlBuffer` (`if Some(&buffer) != new_buffer { buffer.release(); }`). `Cacheable::commit` is `buffer: self.buffer.take()` — a plain move. So overwriting `pending().buffer` from a **pre-commit hook** sends no release at all; do it explicitly or a client recycling a small shm pool stalls forever.
- **Release-on-*drop* is the separate second path: `InnerBuffer::drop` calls `buffer.release()`** (`backend/renderer/utils/wayland.rs`) — which is why `BufferAssignment::Removed` releases the previously committed buffer and `None` does not: `RendererSurfaceState::update_buffer` maps `Removed` → `reset()` → `self.buffer = None`, dropping the last `Arc<InnerBuffer>`. Read the currently held buffer via `states.data_map.get::<RendererSurfaceStateUserData>()` → `RendererSurfaceState::buffer() -> Option<&Buffer>` (`Buffer: PartialEq<WlBuffer>`) to avoid double-releasing one a client re-attached.
- **The same drop signals the explicit-sync release point, from the CPU** (`InnerBuffer::drop`, rev `0eee9828`). It does not wait for the GPU: for a composited window the last clone goes with the next commit, while an earlier frame may still read the buffer. Implicit fences cover that gap, except for Mesa's Vulkan, which stops using them once `wp_linux_drm_syncobj_manager_v1` is offered. `HeldBuffers` (`src/state/held_buffers.rs`) covers it for every buffer that came with a release point: it keeps its own clone and drops it behind a GPU fence. The DRM compositor keeps one too while it scans a buffer out, so the last of the two decides. Without a fence to wait for the hold does nothing, so driftwm creates `DrmSyncobjState` only when the primary GPU can export one (`explicit_sync` in `src/backend/udev/init.rs`).
- **`Capability::ExportFence` alone doesn't mean that a fence can be exported.** It stands for `GL_OES_EGL_sync`, while `EGLFence::export` needs a native fence, which `EGLFence::create` makes only with `EGL_ANDROID_native_fence_sync`. `EGLFence::supports_importing` asks for that extension. `exports_fences` in `src/backend/mod.rs` asks for both.
- **A buffer committed again keeps its first `Buffer`, and with it the first release point.** `update_buffer` compares the `WlBuffer` and leaves the points of the later commit in `DrmSyncobjCachedState::current()`, where the next commit's `merge_into` signals the release point at once. `HeldBuffers::committed` takes them out after `on_commit_buffer_handler`, and they are signalled once the first point is: the DRM compositor's clone may keep the `Buffer` past our fence, up to the flip, and nothing else tells when it is gone. Out of reach: a sync subsurface that commits its shown buffer again and then another one before its parent commits, where the merge comes first; and a client with one timeline for acquire and release points, or for several buffers, that commits a scanned-out buffer twice, where another point of the timeline can pass the first one before the flip. No such client is known.
- **Release points of one surface may be signalled out of commit order**, as when a resize picture keeps an older buffer. That is fine: NVIDIA's EGL and Mesa's Vulkan both have one release timeline per buffer, so no point covers one of another buffer.

### Decorations

- **`XdgDecorationState`** at `smithay::wayland::shell::xdg::decoration::XdgDecorationState`. Mode enum at `wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode` (`ServerSide`/`ClientSide`).
- **`XdgDecorationHandler::decoration_destroyed(&mut self, toplevel: ToplevelSurface)` is a required method** (`xdg/decoration.rs`). It runs from a post-commit hook, once the commit that applies the destruction takes effect and right before `CompositorHandler::commit`, with the toplevel's `decoration_mode` already reset to `None`. The pre-commit side clears `initial_decoration_configure_sent` and sets the mode to `None` in the pending state, the pending configures and the last-acked state.
- **Minimal windows**: force `Mode::ServerSide` on the toplevel — client removes its CSD. Compositor draws no titlebar (still draws shadow + corner clip).
- **KDE server decoration (`org_kde_kwin_server_decoration`, rev `0eee9828`)** — `smithay::wayland::shell::kde::decoration::{KdeDecorationState, KdeDecorationHandler}`. Two mode enums, both `None`/`Client`/`Server`: the manager's at `wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode`, the per-surface one at `…::org_kde_kwin_server_decoration::Mode`. GTK negotiates decorations only over this protocol, never xdg-decoration.
  - `KdeDecorationState::new::<D>(display: &DisplayHandle, default_mode: manager::Mode) -> Self` (`new_with_filter` takes a client filter too). `set_default_mode(&mut self, default_mode: manager::Mode)` only stores the field, and there is no getter.
  - The manager sends `default_mode` in `bind` and never again, so a changed default reaches future binds only. The protocol allows a re-announce, but smithay keeps no list of bound managers to send it to.
  - `KdeDecorationHandler`: `kde_decoration_state(&self) -> &KdeDecorationState` is the one required method. `new_decoration(&mut self, &WlSurface, &OrgKdeKwinServerDecoration)` defaults to a no-op — the protocol has the server send `mode` right after create, so that event is ours to send. `request_mode(&mut self, &WlSurface, &OrgKdeKwinServerDecoration, WEnum<Mode>)` defaults to echoing the client's mode back; `release` defaults to a no-op.
  - Dispatch is `GlobalDispatch2`/`Dispatch2` on smithay's own data types (`KdeDecorationManagerGlobalData`, `GlobalData`, `KwinServerDecorationData`), so `delegate_dispatch2!` covers it.

### Udev/DRM Backend

- **`drm_fourcc::DrmFormat` re-exported as `smithay::backend::allocator::Format`** — smithay renames it.
- **Connector subpixel is `connector::SubPixel`** (not `SubpixelOrder`). From `smithay::reexports::drm::control::connector`.
- **`DrmDevice::create_surface()` needs `&mut self`**.
- **`RegistrationToken` has no `Default`** — calloop tokens can only be created by `insert_source()`.
- **`smithay-drm-extras` comes from git at the smithay rev, with `default-features = false`** — its default `display-info` feature pins its own `libdisplay-info` crate version, which caps the system library the build accepts. `drm_scanner` works without the feature; `connector_display_info` in `src/backend/udev/connectors.rs` reads the EDID instead.
- **`DrmCompositor::frame_submitted()` must be called on VBlank** — otherwise buffers aren't recycled and rendering stalls.
- **LibSeatSession needs `mut`** — `session.open()` requires mutable reference.
- **Libinput `suspend()`/`resume()` take `&self`** (not `&mut self`) — clone is fine.
- **Both Backend enum variants should be `Box`ed** — `WinitGraphicsBackend` ~6.5KB, `GlesRenderer` ~6.3KB. Clippy warns about variant size differences.
- **`FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY` alone scans nothing out** (rev `4cf0b620`, `drm/compositor/mod.rs`): `try_assign_element` returns early unless the flags intersect `ALLOW_SCANOUT` = `PRIMARY | OVERLAY | CURSOR`, which leaves `_ANY` out. `_ANY` only drops the swapchain-format match in `try_assign_primary_plane`.
- **Plane assignment is tested without `ALLOW_MODESET`** (`try_assign_plane` → `test_state(.., false)`), so a client buffer tried on a frame with a pending modeset fails, and `failed_planes.primary` is copied to the next frame's instance while its properties, plane snapshot and the primary plane's properties stay equal. Read the pending state with `compositor.surface().commit_pending()`.
- **A failed commit marks the client buffer failed only for EINVAL** (`handle_flip`: `DrmError::Access` with EINVAL); any other errno marks nothing, and the kernel test is skipped when the new plane config `is_compatible` with the previous frame's.
- **`GbmFramebufferExporter::new(gbm, filter)`**: `From<Option<DrmNode>> for NodeFilter`; `NodeFilter::None` refuses every client dmabuf (`can_add_framebuffer`), and an unmatched filter is `ExportBufferError::Unsupported`, which `select_dmabuf_feedback` reads as no reason (render feedback). The filter is compared with the client dmabuf's `node()`, not with the exporter's own device, and `add_framebuffer` imports a matching buffer into the exporter's GBM device — so a display-only device whose filter names the GPU's render node is handed that GPU's buffers. A buffer it cannot import is `ExportFailed`, read as `ScanoutFailed` (scan-out feedback).
- **`DmabufFeedback` equality short-circuits on `Arc::ptr_eq`**, and `create_global_with_default_feedback` stores a clone of the object passed in, which is what a surface without a `new_surface_feedback` override starts with.

### Multi-GPU (`renderer::multigpu`)

- **`GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>`** — one GLES renderer per render node. `add_node(render_node, gbm)` (no-op if already registered), `remove_node(&render_node)` then `let _ = manager.devices()` to trigger the actual drop. `single_renderer(&node)` → `MultiRenderer` with render == target; `renderer(&render, &target, format)` adds the implicit PRIME copy at `finish()`.
- **`MultiFrame` damage recording**: `clear`/`draw_solid`/`render_texture_from_to` extend a private `damage` vec; the cross-GPU `finish()` copies ONLY those regions to the target. Draws on the `GlesFrame` from its `AsMut` bypass it — `render::bridge::draw_bridged` records the damage with a transparent `draw_solid` (blending stays enabled for non-opaque colors, so it's a visual no-op). `GlesFrame::draw_solid` disables blending only for `color.is_opaque()`.
- **`GpuManager::early_import(target_node, &wl_surface)`** — walks the surface tree and imports committed buffers for `target_node` ahead of rendering. Requires `on_commit_buffer_handler` to have run. Call it from `CompositorHandler::commit`.
- **`MultiRenderer: Offscreen<GlesTexture> + Bind<GlesTexture>`**, but both route to the TARGET device — fine when render == target (`single_renderer`), wrong GPU for a true cross-GPU renderer. `as_mut()` (driftwm's `as_gles_renderer()`) returns the RENDER device's GlesRenderer, so never mix the two on one texture.
- **`MultiRenderer: ExportMem`** routes per variant: `copy_framebuffer` on a `MultiFramebuffer::Target` copies via the target device, and `map_texture` maps the resulting `MultiTextureMapping` on the device that produced it — so bind → render → `copy_framebuffer` → `map_texture` all through the same `MultiRenderer` is cross-GPU-safe.
- **`DmabufFeedbackBuilder`**: `new(main_device_dev_t, formats)`; `add_preference_tranche(target_dev_t, TrancheFlags::Scanout, formats, 4u32..=6)` (flags are not an `Option`; the last argument is the dmabuf protocol version range the tranche applies to) — dedups formats already in an equivalent tranche; empty tranches are simply not sent. `build() -> Result<DmabufFeedback, io::Error>` (writes the format table to a memfd). `DmabufFeedback` is `Clone` + `PartialEq`.
- **`SurfaceDmabufFeedbackState::set_feedback` dedups by content** — `send_dmabuf_feedback_surface_tree` every frame is fine; clients only see actual changes. Selector: `smithay::backend::renderer::element::utils::select_dmabuf_feedback(surface, states, &render_fb, &scanout_fb)` returns `scanout_fb` on `ZeroCopy` / `Rendering{ScanoutFailed|FormatUnsupported}`.
- **`TrancheFlags`** lives at `smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags`.
- **`FormatSet`** (`backend::allocator::format::FormatSet`) has `intersection()`/`iter()` but no `len()` — use `iter().count()`.
- **`DrmSurface`**: `plane_info().formats` = primary-plane `FormatSet`; `planes().overlay` for overlay planes' formats.

### Rust 2024 Edition

- **Temporaries in `if let` live until end of block** — separate `let x = expr.cloned(); if let Some(x) = x {` when needing `&mut self` inside the block.
- **DMA-BUF blocker uses let-chains** — `if let Some(dmabuf) = ... && let Ok((blocker, source)) = ... && let Some(client) = ... { }` is idiomatic Rust 2024.

### Output membership (`SpaceElement` on `Window`)

driftwm drives per-window `wl_surface.enter`/`leave` itself (`DriftWm::refresh_window_outputs`) instead of `Space::refresh`. The relevant `SpaceElement` methods on `Window` (`smithay::desktop::space::SpaceElement`; call fully-qualified — `Window` has inherent methods with clashing names):

- **`SpaceElement::output_enter(&self, output, overlap)`** — inserts `overlap` (relative to the window origin) into the `Window`'s private `WindowOutputUserData` overlap map (keyed by a downgraded `Output`) and calls `refresh()` to push the enter to the toplevel + its popups. Idempotent per output; re-sends on a changed overlap.
- **`SpaceElement::output_leave(&self, output)`** — drops `output` from that map and sends `wl_surface.leave` for the toplevel and every popup. No-op after `Output::leave_all()`.
- **`SpaceElement::refresh(&self)`** — re-runs the per-surface `output_update` for the toplevel and popups from the `Window`'s own overlap map; keeps popup enter/leave fresh without a full diff.
- **`SpaceElement::bbox(&self)`** = `Window::bbox_with_popups()`; **`geometry()`** = the window geometry (decoration-excluded). `Space::refresh` translated the bbox by `location - geometry().loc` before intersecting each output — replicate this when computing overlaps.
- **`Space::refresh` semantics (replaced)** — retained alive elements, diffed each element's bbox against every mapped output's geometry (`output_geometry(o).unwrap_or_else(Rectangle::zero)`), sent `output_enter`/`output_leave` on change, called `SpaceElement::refresh` per element, then `Output::cleanup` per output.
- **`Output::cleanup(&self)`** — prunes dead surfaces from the output's own enter tracking. **`Output::leave_all(&self)`** — sends `wl_surface.leave` for every surface currently entered on the output (used on placeholder-output teardown).
- **`UserDataMap`** is a lock-free append-only boxed list: a `&T` from `get`/`get_or_insert` stays valid across a later `insert_if_missing` of a *different* type, so holding one userdata borrow while a `SpaceElement` method touches another userdata entry is sound.
- **`Output::enter(&self, &WlSurface)` / `Output::leave(&self, &WlSurface)`** (`wayland/output/mod.rs`) — the output keeps its own set of entered surfaces (weak): `enter` sends `wl_surface.enter` (one per bound `wl_output` of the surface's client) only on insertion, `leave` only on removal, so a repeat is silent either way. `leave_all` empties the set, so a later `leave` is a no-op. The set is private: nothing tells whether a surface is entered.
- **`smithay::desktop::utils::output_update(output: &Output, output_overlap: Option<Rectangle<i32, Logical>>, surface: &WlSurface)`** — walks `surface`'s tree: enters each surface whose rect overlaps `output_overlap`, leaves the rest. The overlap is measured from `surface`'s own origin (the walk starts at `(0, 0)` there), not from a bbox origin. `None` leaves every surface, and so does a surface without a buffer, its children with it. The `SpaceElement` impl on `Window` is built on it; for a `LayerSurface` (no `SpaceElement`) call it on the root and on each popup from `PopupManager::popups_for_surface(root)`, whose surface origin is `location - popup.geometry().loc` from the root's, as `LayerSurface::bbox_with_popups` places it.
- `WlPointerHandle::leave` (`seat/pointer.rs`) sends its own `wl_pointer.frame` on version 5 and later; `enter` does not, so an enter is closed by the caller's `pointer.frame`.
- `PointerTarget::replace`'s default is leave the old target, reset the cursor, enter the new one, so it goes through the target's `leave` and `enter`.
- `allow_setting_cursor` (`seat/pointer.rs`) accepts `wl_pointer.set_cursor` on the serial of the last enter, or on a pointer grab started on the client.

# Multi-GPU (PRIME) architecture

How driftwm drives outputs that hang off different GPUs (issue #91) — e.g. a
hybrid laptop whose internal panel is on the iGPU while the HDMI port is muxed
to the dGPU. Reference implementation: niri's `src/backend/tty.rs`.

## The model: render on one GPU, scan out on any

driftwm never splits rendering across GPUs. Every frame for every output is
composited on the **primary GPU** (chosen at startup, see *Choosing the GPUs*;
its render node stored as `UdevRenderer::primary_render_node`). What varies per
output is *scanout*:

- Output on the primary GPU: the composited buffer is scanned out directly
  (or a fullscreen window's own buffer, see *Client buffers*).
- Output on another GPU: the frame is copied to a buffer allocated on that
  GPU's GBM device, and that copy is scanned out (**implicit PRIME**).

smithay's `GpuManager` hides the copy. `backend/udev.rs` holds a
`GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>` — one GLES renderer
per DRM render node — and the render loop picks per surface:

```text
render_node == primary  →  gpu_manager.single_renderer(&primary)
render_node != primary  →  gpu_manager.renderer(&primary, &target, compositor.format())
```

Both return a `MultiRenderer` (aliased `MultiGpuRenderer`), so the rest of the
frame path is identical; in the cross-GPU case its `finish()` performs the
copy (dma-buf import on the target when the driver allows it, CPU copy as a
fallback).

### One staging buffer per GPU pair

smithay keys the intermediate copy buffer by the device pair alone
(`GpuManager::dmabuf_cache: HashMap<(DrmNode, DrmNode), …>`); the output is not
part of the key. Outputs of the same mode size and format on one secondary GPU
therefore composite through one buffer (a different size or format makes smithay
re-allocate it for each frame instead), and `finish()` fences its copy only
against the render that produced it: nothing orders the *next* frame's render
into that buffer after the previous copy finished reading it. With one output on
the node the next frame is drawn only after its own flip, and the flip waits for
the copy's fence; with two (two monitors on one dGPU, a dock) the second frame
can overwrite the staging while the first copy still reads it, and the first
monitor shows the second's frame.

Every render path therefore forces the CPU fence wait for a cross-GPU frame
whose target render node drives more than one output
(`shares_staging_buffer`); the frame drawn on return to the session waits
whatever the count, because the connector rescan that follows can add an output
to the same GPU. That is the same wait
`[backend] wait_for_frame_completion` forces everywhere; it is enabled
implicitly only where the shared buffer makes it load-bearing, so a single
external monitor keeps the asynchronous pipeline.

## Device bookkeeping

- `DriftWm::udev_devices: HashMap<DrmNode, UdevDevice>` — one entry per KMS
  (primary) node. `UdevDevice` is an `Rc<RefCell<DeviceData>>` so the render
  loop, VBlank handlers, and the gamma, screencopy and output-management
  protocol handlers can each hold a handle.
- `DeviceData` owns the `DrmDevice`, connector scanner, and the per-CRTC
  `SurfaceData` map, and records its `kms_node`. The `GbmDevice` and the
  `render_node` are in its `gfx: Option<DeviceGfx>`, always there on the
  primary GPU and on a secondary only while an output is attached. The two
  nodes are distinct on split-DRM systems, where a display-only KMS
  device routes rendering through another GPU's render node. Several KMS
  devices may share one render node; the GPU manager entry is only released
  with the last of them.
- `SurfaceData` (one per active CRTC) owns the `GbmDrmCompositor`, whose
  allocator and framebuffer exporter target *that device's* GBM. The
  exporter's import filter is the device's scan-out node (see *Client
  buffers*); a device without one gets `NodeFilter::None`, which vetoes direct
  scanout of client buffers there.

With `gpus = "all"`, all GPUs are opened at startup (`open_drm` →
`attach_gpu`), each with its own VBlank event source, and `UdevEvent::Added`
adds whole devices at runtime; `gpus = "render"` keeps only the primary and
ignores `Added` (see *Choosing the GPUs*). Under either setting,
`UdevEvent::Removed` removes the opened device it names. Connector hotplug
within a device is a separate, per-device scan (`scan_device_connectors`).

If the *primary* GPU disappears, there is no promotion of a new primary (niri
behaves the same): surviving outputs go dark until restart. `gpu_removed`
still tears down cleanly — the dmabuf global is disabled and destroyed on a
delay, per-surface feedbacks are cleared so no later frame sends one naming
the dead node (this retracts nothing already sent), and the render node is
dropped from the GPU manager.

## The renderer abstraction (`DriftRenderer`)

The whole compose and capture pipeline is generic over
`R: DriftRenderer` (`render/renderer.rs`), instantiated at
`R = MultiGpuRenderer` by the udev backend and `R = GlesRenderer` by winit.
The trait bounds cover what the pipeline needs (`ImportAll + ImportMem +
ExportMem + Bind<Dmabuf> + Offscreen<GlesTexture> + …`) plus two escape
hatches, `AsGlesRenderer` / `AsGlesFrame`, that expose the underlying
GLES renderer/frame of the *render* GPU.

Elements split into two families:

- **Client content** (`WaylandSurfaceRenderElement<R>`,
  `MemoryRenderBufferRenderElement<R>`) stays generic over `R`, so the
  `DrmCompositor` can put a fullscreen window's buffer on the primary plane
  (see *Client buffers*).
- **Gles-only effects** (shader backgrounds, shadows, borders, blur textures,
  tile chunks) only implement `RenderElement<GlesRenderer>`. They are adapted
  with `GlesBridge<E>` (`render/bridge.rs`) or a hand-written
  `RenderElement<MultiGpuRenderer>` impl that draws via `as_gles_frame()`.
  These are never scanned out, only composited.

`drift_render_elements!` generates the `OutputRenderElements<R>` enum with
`RenderElement` impls for both concrete renderers.

### The bridged-damage rule

smithay's `MultiFrame` tracks which regions were drawn through *its own*
methods (`clear`, `draw_solid`, `render_texture_from_to`) and its cross-GPU
`finish()` only copies those regions to the target GPU. Drawing through
`as_gles_frame()` bypasses that tracking — the pixels land on the render GPU
but are never copied, leaving stale trails on the secondary output wherever
only bridged elements repainted (driftwm's background is an opaque
full-screen bridged element, so the damage tracker never `clear()`s under it;
niri dodges this by accident because its damaged pixels are always covered by
a recorded `clear` or a stock smithay element).

Every `RenderElement<MultiGpuRenderer>::draw` impl that goes through
`as_gles_frame()` must therefore first call
`render::bridge::record_bridged_damage(frame, dst, damage)` — on a cross-GPU
frame, a fully transparent `draw_solid` on the `MultiFrame`: a visual no-op
(blending stays enabled for non-opaque colors) that records the damage for the
PRIME copy. On a same-GPU frame there is no copy and the call draws nothing.
The frame cannot tell which it is, so the udev render loop sets the
thread-local `bridge::CROSS_GPU_FRAME` together with `frame_is_cross_gpu`
(`set_frame_cross_gpu`).

### Offscreen renders on cross-GPU frames

On a cross-GPU `MultiRenderer`, `Offscreen<GlesTexture>`/`Bind<GlesTexture>`
allocate and bind on the *target* (scanout) GPU, while `as_gles_renderer()`
is the *render* GPU — two GL contexts that can't share textures. Two
consequences:

- **Capture readback** (`render_to_offscreen` in `render/capture.rs`) renders
  *and* reads back entirely through `R`: the `MultiRenderer`'s
  `copy_framebuffer`/`map_texture` route to whichever GPU owns the
  framebuffer/mapping. Never read an `R`-bound texture back through
  `as_gles_renderer()`. The dmabuf capture path (`render_to_dmabuf`) has no
  readback and is naturally cross-GPU-safe.
- **Blur is skipped on cross-GPU frames** (`frame_is_cross_gpu`, set per frame
  by the udev render loop). The blur pipeline interleaves frame-renderer binds
  with raw GLES passes on the primary context; smithay exposes no handle to
  the target GPU's `GlesRenderer`, so there is currently no correct way to run
  it for a secondary-GPU output. Windows on such outputs render without blur.

## Client buffers

A client buffer is imported on the primary GPU when a frame draws it, which
stamps it with the primary render node unless its client named another GPU
itself. A frame may instead put it on the primary plane (direct scan-out), and
only when `primary_plane_flags` in udev.rs says so:

- `[backend] disable_direct_scanout` is off;
- a fullscreen window conceals the output's canvas
  (`fullscreen_conceals_canvas`, so not a window with a rule `opacity` below
  1.0), and the frame is not a lock frame;
- a client fullscreen window is drawn in the frame
  (`visually_fullscreen_windows_on` is not empty): a suspended stand-in, or a
  frozen exit picture whose window is gone, would leave an overlay surface or
  a cursor as the last element;
- no overlay-layer surface is mapped on the output: an opaque one covering the
  output would be the last element in the window's place, and one drawn over
  the window keeps it composited anyway;
- the output has no refusal on record (below);
- the DRM surface has no modeset pending (DPMS on, a VT return, a new mode).
  smithay tests that frame's plane assignment without allowing the modeset, so
  a client buffer tried there fails, and smithay keeps it marked as failed for
  as long as the buffer's properties stay the same. That frame sends no dmabuf
  feedback either, so the window's client is not switched to the default
  feedback and back for one composited frame.

Then both `ALLOW_PRIMARY_PLANE_SCANOUT` and `ALLOW_PRIMARY_PLANE_SCANOUT_ANY`
go on; smithay tries no plane at all unless the flags hold one of
`ALLOW_SCANOUT`, which `_ANY` alone is not. smithay puts the window's buffer on
the plane only when it is the last element left to draw, so a fullscreen
window drawn under anything else (a notification, the error bar, a cursor
drawn into the frame) is composited, and is sent the default feedback until
it is alone again. No other window and no layer or lock surface is
ever scanned out, and overlay planes stay off.

**Which devices.** `probe_gfx` records a scan-out node per device
(`DeviceGfx::scanout_node`): the render node its graphics run on, whenever
they render in hardware. A software renderer gets `None`: `dmabuf_imported`
stamps every client buffer it adopts there with the primary render node, so a
filter naming that node would hand the display buffers no hardware rendered.
The exporter's import filter is the scan-out node, so a buffer from any other
node, and every buffer under `None`, is composited. On a one-GPU machine the
filter is the primary render node, which every client buffer carries. On a
board whose display controller and GPU are separate devices (the display card
has no render node; its graphics run on the GPU's), the filter is the GPU's
render node, which is the primary and which every client buffer carries: the
client buffer is handed to the display controller and goes on its plane when
the kernel accepts it; otherwise the frame is composited. On the outputs of a
second GPU whose render node is not the primary's, the filter is that GPU's
node, which a client buffer carries only when its client names that GPU
itself, so they composite every other client buffer.

**Feedback.** Every client starts with the default feedback of the dmabuf
global (primary render node, its import formats). On a device with a scan-out
node each output also builds `SurfaceDmabufFeedback { render, scanout }`
(`surface_dmabuf_feedback`): `render` is the global's default feedback object
itself, and `scanout` adds `TrancheFlags::Scanout` tranches targeting the
output's KMS device, listing plane formats intersected with the primary's import
formats, primary-plane-only ones first. After a rendered frame with no modeset
`render::send_dmabuf_feedbacks` picks one per surface with smithay's
`select_dmabuf_feedback`: a surface whose buffer went on the plane, or was
tried and failed the test or the plane's formats, gets `scanout`; every other
surface gets `render`. smithay sends a feedback only when it differs from the
surface's current one, so a client sees scan-out tranches once it is
fullscreen and tried for the plane, and gets the default back when it stops
being a candidate. The outputs of a device whose graphics run on a node other
than the primary's build tranches with `Linear` modifiers only, which only a
client that names that node itself can be sent: no other client buffer there
passes the filter. A separate display controller rendering on the primary's
node gets the full modifier set, like a one-GPU machine.

**The refusal guard.** smithay marks a client buffer as failed only when the
kernel answers EINVAL, and it skips the kernel test when the plane's
properties match the previous frame's. Any other errno would have every later
frame try the same buffer again and leave the output frozen on the last frame
that landed. So when a commit with a client buffer on the primary plane fails,
`SurfaceData::scanout_refused` is set, a warning names the output, and the
output is redrawn at the next refresh, composited. The guard runs on every
device; the flag stays set until the output's canvas is no longer concealed by
a fullscreen window, or the session resumes.

## Debugging notes

- driftwm's tracing goes to **stdout**; capture logs with `> log 2>&1`.
- At output creation on a device with a scan-out node, an info log prints the
  feedback tranche sizes: `dmabuf feedback for cardN: X plane formats, Y
  render-node formats, scanout tranches A + B`. `0 + 0` means the plane/render
  format intersection broke.
- `driftwm msg debug-counters` reports `direct_scanout_outputs`, the number of
  outputs whose frame on screen is a client buffer on the primary plane.
- To watch a client receive scanout tranches:
  `WAYLAND_DEBUG=1 mpv --fs … 2>&1 | grep -E "tranche|main_device"` — look
  for `tranche_flags(1)` bursts after going fullscreen.

## Lazy secondary-GPU init and per-device CRTC keys

- Only the primary render GPU creates its GBM device, EGL context and GLES renderer at startup (with one exception, under *Choosing the GPUs*). Secondary GPUs keep just their DRM fd and connector scanner open. When the first connector on them is connected, `probe_gfx` runs on a worker thread, then `register_gfx` on the event loop; the render node is removed from the `GpuManager` again once their last output disconnects. Only that rendering context is lazy: every secondary is still opened at startup, and its connectors are read then and on every display change event. Whether an idle dGPU runtime-suspends shows in `/sys/bus/pci/devices/<addr>/power/runtime_status`. Hotplug detection on a runtime-suspended dGPU is driver-dependent.
- CRTC handles are only unique per device, so per-output bookkeeping (`frames_pending`, `fence_failures`, estimated-VBlank timers, lock-frame tracking) is keyed by `CrtcKey = (DrmNode, crtc::Handle)`.

## Choosing the GPUs (`[backend] render_gpu`, `gpus`)

- `render_gpu` orders the candidates: `auto` keeps smithay's boot-GPU-first order, `integrated`/`discrete` classify each card from sysfs (`gpu_select::classify`, no device open), a path picks one card. A named choice becomes the primary if its GLES renderer initialises in hardware, connected display or not. Otherwise, as with `auto`, the primary is the first candidate that has a connected display and whose GLES renderer initialises; a candidate passed over stays open as a secondary under `gpus = "all"`. A GPU that renders in software is passed over too; only when no candidate with a connected display renders in hardware does the first one refused for that become the primary, with a warning. A secondary never renders in software. An unmatched setting logs and falls back to auto.
- `gpus = "render"` stops after the primary: a candidate passed over on the way to it is closed again, no later one is opened, and `UdevEvent::Added` for other GPUs is ignored (their monitors stay dark). `gpus = "all"` also opens the rest, lazily (above).
- dGPU-as-primary works the same way in reverse: the iGPU becomes a secondary and the eDP panel scans out a PRIME copy. When the named render GPU has no connected display, the first other GPU that has one gets its graphics at startup instead of lazily, so startup finds an output.
- A secondary whose bring-up fails (dGPU still resuming, EGL error) has its connector scanner reset and is rescanned after 3 s, up to 5 times. One whose probe finds only software rendering is not retried: it logs one warning, and its connectors start no further probe until one of them is unplugged; the next monitor plugged in then gets one new probe (`DeviceData::software_only`).
- Screen capture on a secondary-GPU output renders on a primary-only renderer: `Bind`/`create_buffer` on a cross-GPU `MultiRenderer` target the scanout GPU, which cannot bind client buffers allocated on the render GPU. A parked ext-image-copy-capture frame of the output is judged on the output's own cross-GPU elements, and the output is recomposed on the primary renderer only to deliver a frame of it (a session's first, or a parked one whose content changed) or a pending wlr-screencopy copy; a window capture takes that renderer without a recompose.
- Known limits: a secondary GPU whose only monitors are DPMS-off keeps its renderer (it releases on disconnect, not on blank); VT switch re-activates every opened GPU's DRM master once.

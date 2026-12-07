# Multi-GPU (PRIME) architecture

How driftwm drives outputs that hang off different GPUs (issue #91) — e.g. a
hybrid laptop whose internal panel is on the iGPU while the HDMI port is muxed
to the dGPU. Reference implementation: niri's `src/backend/tty.rs`.

## The model: render on one GPU, scan out on any

driftwm never splits rendering across GPUs. Every frame for every output is
composited on the **primary GPU** (chosen at startup, see *Choosing the GPUs*;
its render node stored as `UdevRenderer::primary_render_node`). What varies per
output is *scanout*:

- Output on the primary GPU: the composited buffer is scanned out directly.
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

## Device bookkeeping

- `DriftWm::udev_devices: HashMap<DrmNode, UdevDevice>` — one entry per KMS
  (primary) node. `UdevDevice` is an `Rc<RefCell<DeviceData>>` so the render
  loop, VBlank handlers, and the gamma/DPMS protocol handlers can each hold a
  handle.
- `DeviceData` owns the `DrmDevice`, `GbmDevice`, connector scanner, and the
  per-CRTC `SurfaceData` map. It records both its `kms_node` and its
  `render_node` — distinct on split-DRM systems, where a display-only KMS
  device routes rendering through another GPU's render node. Several KMS
  devices may share one render node; the GPU manager entry is only released
  with the last of them.
- `SurfaceData` (one per active CRTC) owns the `GbmDrmCompositor`, whose
  allocator and framebuffer exporter target *that device's* GBM. The exporter
  takes no import filter (`NodeFilter::None`), which vetoes direct scanout of
  client buffers: every client surface is composited.

With `gpus = "all"`, all GPUs are opened at startup (`open_drm` →
`attach_gpu`), each with its own VBlank event source, and `UdevEvent::Added`
adds whole devices at runtime; `gpus = "render"` keeps only the primary and
ignores `Added` (see *Choosing the GPUs*). Under either setting,
`UdevEvent::Removed` removes the opened device it names. Connector hotplug
within a device is a separate, per-device scan (`scan_device_connectors`).

If the *primary* GPU disappears, there is no promotion of a new primary (niri
behaves the same): surviving outputs go dark until restart. `gpu_removed`
still tears down cleanly — the dmabuf global is disabled and destroyed on a
delay so nothing keeps advertising the dead node, and the render node is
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
  `MemoryRenderBufferRenderElement<R>`) stays generic over `R`. Client
  buffers are never scanned out directly (see the exporter above).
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

Clients get only the default dmabuf feedback of the dmabuf global, which
names the primary render node. A client buffer is imported on the primary GPU
when a frame draws it.

## Debugging notes

- driftwm's tracing goes to **stdout**; capture logs with `> log 2>&1`.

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

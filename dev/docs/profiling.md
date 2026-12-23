# Profiling driftwm

driftwm is instrumented with [Tracy](https://github.com/wolfpld/tracy) behind
the `profile-with-tracy` cargo feature. The feature compiles out completely
when off — no runtime or binary cost in normal builds — so the instrumentation
stays in the tree permanently.

## 1. Build the Tracy server (one time)

The GUI/CLI server must match the `tracy-client` crate version in `Cargo.toml`
(currently 0.18.x → Tracy v0.13.x). Distro packages are often mismatched or
ship no aarch64 GUI, so build from source:

```sh
git clone https://github.com/wolfpld/tracy ~/tracy
cd ~/tracy
git checkout v0.13.1          # match the tracy-client version table
# GUI (optional, needs GTK/wayland dev libs):
cmake -B profiler/build -S profiler -DCMAKE_BUILD_TYPE=Release
cmake --build profiler/build -j2     # -j2: template-heavy, ~1-2 GB/core
# CSV exporter (required for dev/scripts/tracy_analyze.py):
cmake -B csvexport/build -S csvexport -DCMAKE_BUILD_TYPE=Release
cmake --build csvexport/build -j2
# Command-line capture (required for the headless path below):
cmake -B capture/build -S capture -DCMAKE_BUILD_TYPE=Release
cmake --build capture/build -j2
```

The build wants `cmake`, a C++ compiler, `patch` and the OpenSSL headers.

If GCC rejects `tracy_robin_hood.h` (`UINT64_C not declared`), add
`#include <cstdint>` near the top of `~/tracy/server/tracy_robin_hood.h`.

## 2. Capture

```sh
cargo run --release --features profile-with-tracy            # udev (from a TTY)
cargo run --release --features profile-with-tracy -- ...     # winit (nested)
```

Connect the live GUI (`~/tracy/profiler/build/tracy-profiler`) before or during
the run, then **drive the interaction you want to measure** (pan, zoom, a
window animation). Save the capture to a `.tracy` file from the GUI.

Tips for a clean capture:
- Profile one interaction at a time on an **empty canvas** when measuring the
  background, so the background dominates the frame.
- Pan/animate *continuously* for several seconds — steady-state cadence matters
  more than one-off frames.
- The render loop parks when nothing moves, so idle pauses appear as
  multi-second frame intervals. The analyzer filters these out (see below).

Cargo features:
- `profile-with-tracy` — spans + frame marks.
- `profile-with-tracy-ondemand` — only profiles while a server is connected.
- `profile-with-tracy-allocations` — also profile the global allocator.

## 3. Analyze

```sh
dev/scripts/tracy_analyze.py CAPTURE.tracy
```

Reports per-zone exec times and the **active** frame cadence (idle gaps >100 ms
removed), classified by vblank multiple (1 vblank ≈ 60 fps, 2 ≈ 30 fps). For a
display that is not 60 Hz, pass its rate: `--refresh-hz 75`.

The analyzer is generic: when a code path emits a Tracy *plot*, bucket frame
times by it. The chunked tile-bg plots `bg_chunks.target_lod`, so:

```sh
dev/scripts/tracy_analyze.py CAPTURE.tracy --bucket-by bg_chunks.target_lod
```

gives per-LOD frame-time tables (both exec time and frame-to-frame interval —
the interval table is the one that shows stutter). Any future plot works the
same way — add the plot in the code, pass its name to `--bucket-by`, no script
change needed. For the winit backend, pass `--frame-zone winit::frame` (the
default is `udev::render_frame`).

Per-frame diagnostic plots emitted by the compositor:

- `frame.commits` — wl_surface commits since the previous rendered frame
  (udev only; reset every render, so single-output sessions only). Bucketing
  intervals by this tests whether stutter correlates with client rendering
  activity (GPU contention from client work).
- `frame.visible_windows` / `frame.shadow_elems` — composition load per frame,
  emitted from compose_frame (both backends). Bucketing by these tests whether
  stutter scales with window/shadow count.

`--gpu` adds GPU zone stats (smithay's `tracy_gpu_profiling` timer queries),
split by proximity to slow frames. Reading it: if *fixed-work* zones (`clear`,
`draw_solid`) stretch near slow frames while their calm medians stay normal,
the whole GPU is intermittently stalled/contended — pointing at GPU contention
(e.g. client rendering) or power-state dips rather than any one expensive
shader.

`--json PATH` also writes the summary to PATH: the frame count, the cadence
with its gaps and share of late frames, and the top zones. `--compare A.json
B.json` prints two such summaries side by side, with B - A.

The script finds `tracy-csvexport` via `$TRACY_CSVEXPORT`, then PATH, then
`~/tracy/csvexport/build/`. `rig profile` finds `tracy-capture` the same way,
via `$TRACY_CAPTURE`.

## Headless, in the VM rig

The VM rig ([rig.md](rig.md)) captures without a person or a GUI:

```sh
cargo build --release --features profile-with-tracy-ondemand --bin driftwm
dev/rig/rig up --bin target/release/driftwm
dev/rig/rig profile camera-flights --seconds 20
```

`rig profile` runs the load's setup phase if it has one, captures through a
loopback-only forward while the load runs, and analyzes the capture at the
guest's 75 Hz. A load that fails ends the profile with no summary. The
capture, the summary (with the load's cost line) and the load's log land in
`target/rig/profile-<time>-<load>/`.

The guest renders on its CPU: its numbers compare one build with another
under the same load, and say nothing about a real GPU. Take each capture twice
and discard the first after a boot.

## Headless, on real hardware

The rig's hardware target ([rig.md](rig.md#real-hardware)) captures on this
machine's own GPU and panel, under the same rule 4.

```sh
cargo build --release --bin driftwm --features profile-with-tracy-ondemand,tracy-client/only-localhost
dev/rig/rig --hw profile camera-flights --seconds 20
dev/rig/rig --hw profile camera-flights --seconds 20 --bin PATH --compare DIR
```

`rig --hw profile` needs exactly one lit output and judges frames against its
refresh rate. The files land in `target/rig/profile-<time>-<load>-hw/`;
`--compare DIR` prints an earlier run's numbers beside this one's. Only loads
with `# rig-hw: yes` run here. For the GPU's share, run the analyzer on
`capture.tracy` with `--gpu`.

## Loads

`dev/rig/loads/` holds the loads `rig profile` runs. `RIG_LOAD_WINDOWS`
sets the window count where a load's header names it, `RIG_LOAD_BURST` the
burst.

| Load | What it stresses | Hardware |
| --- | --- | --- |
| `camera-flights` | camera flights and zooms over a small canvas | yes |
| `many-windows` | flights whose next target comes before they land | yes |
| `zoom-out` | pans at the far end of the zoom, in to 1 and out again | yes |
| `open-close-burst` | ten terminals opened, placed, closed by id and gone | yes |
| `busy-client` | flights over a terminal printing without pause | yes |
| `msg-resize` | terminals resized in turn, the camera at rest | yes |
| `swipe-pan` | a three-finger swipe panning back and forth | no |
| `pinch-zoom` | a three-finger pinch zooming out and back in | no |
| `drag-window` | a window dragged along a row, snapping to what it passes | no |
| `drag-resize` | a window resized by its corner, out and back | no |
| `drag-edge-pan` | a window dragged in circles, then edge-panned | no |
| `idle-empty` | nothing on the canvas | yes |
| `idle-windows` | terminals at rest, all on screen | yes |
| `idle-clock` | the same plus a terminal printing the time each second | yes |

The cadence buckets frames as 1, 2 and 3+ vblanks; `late frames %` is the
share of 2 and 3+. Profile the injected-input loads with `--seconds 25` or
more, since their devices appear first. For an idle scene, read `frames`
(render attempts): none for `idle-empty`, about one a second for `idle-clock`.

### Writing a load

A load is an executable in `dev/rig/loads/`. Within its first ten lines it
says `# rig-hw: yes` or `# rig-hw: no (REASON)`, and `# rig-setup: yes` when it
has a setup phase. `rig profile` then runs
`LOAD --setup` first, outside the capture (limit `RIG_SETUP_TIMEOUT`, 300 s),
and `LOAD SECONDS` under it.

`lib.bash` holds the shared session functions `s_*`. A loop runs inside the
session as one `rig sh`: a `rig msg` from the host costs an ssh round trip,
whose jitter would read as the compositor's. Wait by polling with a
deadline, address windows by id (an app-id selector matches substrings), use
only verbs both builds under comparison have, and print the cost line
(`s_cost_begin`, `s_cost_end`). A load that injects input uses the
long-lived input tool (`input_open`, `input_send`, `input_close`) and calls
`vm_only`, which refuses `--hw`.

To run a load without a capture, `rig restart`, then
`dev/rig/loads/many-windows --setup`, then `dev/rig/loads/many-windows 20`.
For cost numbers use a plain release build: a connected profiler keeps a
thread busy.

## Where instrumentation lives

- `src/main.rs` — Tracy client startup + optional profiling allocator.
- `src/backend/udev/frame.rs` / `src/backend/winit.rs` — per-frame span + frame mark.
  udev `render_frame` splits into `udev::build_cursor_elements`,
  `udev::compositor_render_frame`, `udev::queue_frame`, `udev::captures`,
  `udev::post_render`.
- `src/render/mod.rs` — `compose_frame` span, split into `compose::windows`,
  `compose::layers`, `compose::blur`.
- `src/render/shader_chunks.rs` — `ShaderChunkCache::render_elements` span, with a
  per-bake `bake::alloc` / `bake::render` split.
- `src/render/tile_chunks.rs` — chunked tile-bg spans + `bg_chunks.*` plots.

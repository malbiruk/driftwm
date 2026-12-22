# To do

Open work that is not filed as an issue, grouped by area. Behaviour that reads
like a bug but is settled — what input hit-tests, what a configured size means,
what the resize band and a drawn border take — lives in
[caveats.md](caveats.md); do not re-file it here. Line numbers drift; re-verify
on pickup. Profiling tooling: [profiling.md](profiling.md).

## Pointer focus

- **One hit test, not two.** `focus_under` (`src/state/viewport_animation.rs`)
  is a second cascade that forks on the cached `pointer_over.is_layer()`, omits
  `pinned_window_under`, and omits the fullscreen cull of Top/Bottom. It feeds
  `warp_pointer`'s grabbed branch and `cursor_over_surface`, which
  `new_constraint` uses to decide whether to refresh — for a pinned window it
  always answers "not over", and only the lock guard in the pull saves it. Make
  `focus_cascade` return a `PointerPick { under, over: PointerOver }` so the
  classification travels with the result, have `pointer_focus_under_pick`
  assign `pointer_over`, and delete `focus_under`.
- **The pull refreshes `wl_pointer`, not the tablet tool's own focus.** A window
  closing or moving under a *resting* pen leaves `tool.down` aimed at the tool's
  cached surface until the pen moves. Low; the pen's next event corrects it.
- **The hold's rect is predicted from the configured size**, but the settle that
  ends it reads the committed size. A client answering at a size other than the
  one configured (min/max constraints, aspect-ratio clients) has the hold
  evaluated against a rect it never occupies. Self-limiting; note only.

## Session lock

- **Keyboard reaches the lock surface before `locked` is sent.** `enter_locked`
  focuses the lock surface while `pending_confirmation` is still `Some`, and
  every lock-surface commit in `Locked` does too. On the backstop path (an
  output that never presents) the user types into a visible prompt for up to a
  second, and a password landing inside that second meets `invalid_unlock` on
  the locker's `unlock_and_destroy`. Input does not re-light panels while the
  confirmation is pending, so the backstop's blank lands and the window is
  bounded by `LOCK_CONFIRM_TIMEOUT`; what remains is the second itself. The
  only closer is handing focus over from `finish_lock_confirmation`, after
  `locker.lock()` — a prompt deaf for one refresh normally and for the backstop
  second on a broken output. The no-flash guarantee is not up for negotiation.
- **Immediate confirmation on dead-lock takeover.** The replacement path
  re-enters `Pending` and re-awaits surfaces and presents, up to a second of
  extra `locked` latency for the new locker; lock frames are already on every
  output, so confirming at once is sound. Only if the keyboard-handoff reason
  given in the takeover arm's comment is not load-bearing — the commit arm
  already hands a late surface the keyboard from `Locked`.

## Virtual keyboard

Smithay's virtual keyboard is handler-based (`VirtualKeyboardHandler::
process_virtual_keyboard_event`, events through the same input pipeline as a
physical key), and its user data is not a blanket-dispatched generic, so
neither vendoring reason — the un-wrappable blanket dispatch, and compositor
bindings from a virtual key — holds against the pinned revision; the vendored
copy stays until driftwm ports to it. Port the seat-keymap swap and its
layout/caps/num save-restore; keep the text dedup. Everything below is worth
doing only if that port is far off.

- **Modifier order.** The vendored copy relays a client `modifiers` request at
  arrival (before or after its `key`, as the client sent them); smithay's seat
  path sends the `key` and then the `modifiers` it caused. A port inherits
  smithay's order.

- **A failed restore loses the record.** `restore_seat_keymap` takes
  `foreign_keymaps` before `KeymapFile::send` can fail, so a client whose
  restore errors is stranded on the virtual keymap with no record left to retry.
  Re-push on `Err`.
- **`release_forwarded` releases into the current focus.** If focus moved
  between the press and the keyboard's destruction, the old client already got
  `leave` and the new one receives a release without a press. Inert for
  toolkits, but wrong; record the target `wl_keyboard` per forwarded key, or
  clear `forwarded` on focus change.
- **No idle activity from virtual keys.** `notify_activity` runs only on the
  physical path and at unlock, so remote or scripted typing never resets the
  idle timer.
- **`virtual_key_binding` lacks the `layout_independent` fallback** the physical
  filter applies (`src/input/keyboard.rs`); an on-screen keyboard on a
  non-Latin layout misses Latin-named bindings.
- **Key state `2` (repeated) reads as a release** at the `Key` arm; treat it as
  neither, or as pressed.
- **`KeymapFormat::NoKeymap` is rejected**, then the client is fatally errored
  on its first key. Accepting it as "keycodes are in the seat's keymap" is what
  the handler-based version does.
- **Serials go backwards within one batch.** The key's serial is minted before
  `restore_seat_keymap` mints its own for the `modifiers` resync, so the client
  sees `modifiers(N+k)` then `key(N)`, against the serial rule in `caveats.md`.
  Fix by minting after the restore.
- **`held_keymap_count` filters dead weaks**, so the leak counter is blind to
  the one thing that accumulates — stale records for destroyed `wl_keyboard`s.
  Bounded in practice by the `retain` in `send_keymap`, but the diagnostic does
  not prove it.
- **Upstream: `Keymap::new_from_fd` mmaps `size` bytes with no fstat or cap**, so
  a client-supplied `size` past the backing file SIGBUSes the compositor on the
  first read. driftwm reads instead of mapping. Smithay/smithay#2262 (open) adds
  a size check; its review says a client can still shrink the file afterwards.

## Touch and tablet

- **A touch drag the compositor takes over never ends the app's touch point.**
  The xdg move request arrives after the hardware frame that settled the
  finger's `down`, and smithay's `cancel` skips settled slots, so
  `cancel_unframed_touch` at the move-request site has nothing to revoke: the
  app keeps a live touch point until its slot is reused by a later `down`.
  Ending it properly means a synthetic `up` (or `cancel`) on that slot alone
  before the grab installs; smithay has no per-slot cancel, so the `up` is the
  candidate. Toolkits tolerate the stale point; a canvas app mid-stroke may
  not. A drag-and-drop gets that `up` once its finger lifts and the drag is
  gone (`on_touch_up`); one cancelled while the finger stays down (a lock, a
  hardware cancel) still leaves the point open.
- **Only libinput's cancels release a removed touchscreen's fingers.**
  `DeviceRemoved` does nothing for touch: the seat slots of fingers still down
  when a touchscreen goes are released by the `TOUCH_CANCEL` libinput posts for
  each of them first (see `smithay-api.md`), on unplug and suspend alike. A
  slot leaked any other way stays claimed for good, and the one-finger gate on
  touch drags then refuses every later drag.
- **The hold-back's no-timer fallback never returns.** When the event loop
  refuses the flush deadline's timer, `hold_touch_event` flushes at once
  through the public touch handle, but it runs inside the gesture grab's
  `down`, which holds that handle's mutex. Reachable only if inserting a timer
  fails; a flush through the grab's inner handle, as a lift does, would close
  it.
- **Upstream: a refused `start_drag` leaves its source waiting.** smithay
  denies a drag whose serial names no grab
  (`wayland/selection/data_device/device.rs`) without telling the source, so
  the toolkit waits for a `cancelled` that never comes (GTK4 keeps the dragged
  item faded). A touch drag is refused that way when a finger already rests on
  another client, so the grab holds that finger's serial, and a second finger
  drags in the app; and when the request arrives after the last finger's lift
  has ended the grab. The denial calls no handler, so driftwm cannot answer it;
  smithay should cancel the source.
- **Upstream: a drag with no data source sends another client motion, drop and
  leave without enter.** `DnDGrab::update_focus` (`input/dnd/grab.rs`) records
  the surface under the drag as its focus whatever `enter` did, and
  `WlSurface`'s `enter` sends nothing to another client's surface when there is
  no source to offer; the later `motion`, `drop` and `leave` reach that client
  all the same. Pointer drags do it too; a touch drag reaches it because the
  drag is offered to the surface under its finger.
- **Upstream: `wl_seat.get_touch` panics on a slot focused with no stored
  serial.** A new `wl_touch` replays a `down` for every slot focused on its
  client, indexing `last_down` by the slot (`wayland/seat/touch.rs`,
  `new_touch`), but a touch `cancel` clears all of `last_down` while leaving
  settled slots focused. A client binding `wl_touch` again after a cancel
  that left one of its points open (a finger down before a lock, a compositor
  move) takes the compositor down. Worth an upstream issue: the replay wants a
  `get` that skips a slot with no serial.
- **Upstream: a client binding tablet-v2 while the pen is already in proximity
  gets `proximity_in` and `frame` but no position** — smithay's late-bind path
  carries a literal TODO for axis, motion and button. The client knows it is in
  proximity but not where until the next pen event. Matters for an app that
  binds tablet-v2 lazily on first contact.

## Smithay workarounds that duplicate upstream

- **Layer and lock orphan-commit neutralisers.** Smithay's layer and lock
  pre-commit hooks return early while their role object is destroyed, which
  is what `LayerDestroyedMarker` (`src/handlers/layer_shell.rs`, set in
  `layer_destroyed`, cleared in `new_layer_surface`), the layer branch of the
  `new_surface` hook (`src/handlers/compositor.rs`) and
  `neutralise_orphaned_lock_commit` (same file, with `LockRoleMarker` in
  `src/handlers/mod.rs`) were added for. Removing them reopens one case: a
  `wl_surface` with two live roles whose stale role is destroyed, after which
  smithay's hook validates the live role against zeroed state and posts errors
  on it. Decide whether that case, which needs a client protocol violation, is
  worth keeping them for. Tests that lose their point: the
  `an_orphaned_layer_commit_*` and `a_role_recreated_after_an_orphaned_*` pair
  in `src/tests/configure_sequences.rs`, and the `an_orphaned_lock_commit_*`
  family with `orphan_the_role` and the retake and declined-role tests in
  `src/tests/session_lock.rs`; the "still errors" guards test smithay's own
  checks and stay.
- **`LibinputBatches` does not forward `before_sleep`.** Smithay's libinput
  source wakes itself through that hook (`NEEDS_EXTRA_LIFECYCLE_EVENTS`)
  when libinput has events queued. `take_startup_devices` drains by hand; the
  resume path (`libinput.resume()` in the session handler) drains nothing and
  leaves what suspend and resume queue until the fd next wakes. Forwarding the
  inner hook would cover both. `take_startup_devices` also keeps only
  `DeviceAdded` on purpose (lid and tablet-mode toggles and tool proximity are
  dropped), which a forwarded wake-up would deliver whole.

## Performance

The B-series perf push and the blur cluster it deferred (B5b, S1, B12) have
shipped. What remains is opportunistic — do only if a profile flags it.

- **Gigapixel-TIFF decoder pool** has no cancellation of stale in-flight
  decodes; blobs upload regardless of visibility and back up during fast pans
  (`src/render/tile_worker.rs`, `tile_chunks.rs`). Cancel unwanted requests,
  drop off-viewport responses, bound the queue.
- **Held repeatable key and the exec loading cursor mark every output dirty** at
  refresh rate (`src/backend/udev.rs`). Mark only the active/cursor output.
  Single-output-marginal; likely not worth it.
- **Latent frame spikes** (config-dependent): synchronous shader-chunk bakes
  mid-frame (`src/render/shader_chunks.rs` — pre-bake a margin ring, pool the
  FBO); gigapixel-TIFF tile uploads up to ~25 ms/frame on the render thread
  (`src/render/mod.rs` — time-budget, or upload after `queue_frame`); the shadow
  shader evaluates ERF quadrature over the full window+pad quad
  (`src/shaders/shadow.glsl` — early-out interior fragments).
- **Redundant composites in non-integer refresh:content beats.**
  `compose_frame` runs before the frame is queued and `post_render` runs
  unconditionally after it, outside the match that catches `EmptyFrame`. At
  ratios like 144 Hz/60 fps video a second client commit can land mid-cycle and
  force a full `compose_frame` that smithay then drops as `EmptyFrame` — GPU
  work with no page flip, plus a callback send. Bounded by the estimated-vblank
  timer and only during active rendering. Fix: skip the compose and the
  callback send on the `EmptyFrame` path. The VBlank handler's direct
  `render_frame` is *not* worth routing through the `render_if_needed` gate: it
  clears `frames_pending` and the estimated timer just above, so the gate's
  waiting conditions already hold there, and it carries its own copy of the
  gate's DPMS-off check.
- **Animations sampled at `Instant::now()`** rather than predicted presentation
  time — a small judder source.
- **VRR.** driftwm has none; `src/protocols/output_management.rs` carries a
  stub. On-demand VRR by window visibility is a gaming pass that comes after
  the feature itself.

## Correctness

- **Adopting a stand-in reads the stage position, not the in-flight visual.**
  `adopt_relaunched` takes `stage.position_of` — the destination — so adopting
  a stand-in that a neighbouring cluster shift pushed within the last few
  hundred ms teleports the departing chrome to the end of the slide in one
  frame. The dismiss half is fixed; adopt is not, because seeding only the fade
  leaves the two crossfade halves offset for its whole life (worse than the
  pop), and seeding the incoming window too means converting a deliberate hold
  — `from == target`, which holds the slot until the client acks — into a
  finite leg in exactly the window that hold exists to cover, plus reassembling
  the CSD bar offset by hand. Cosmetic, narrow, and not the one-liner it looks
  like.
- **The stale-frame guard reads *unacked* configures, so an early-acking client
  goes unguarded.** `owes_a_configured_size` (`src/state/resize.rs`) scans
  `pending_configures()`, which empties the moment a client acks — and toolkits
  routinely ack before they redraw, so the stale frames that follow read as a
  grow past the settled footprint and get the window relocated beside a
  neighbour. Every defence so far is per-path: the fit/fill/fullscreen exits
  survive only because they leave a `pending_recenter` that gates the reflow,
  and the relaunch adopt because it owes its stable snap rect until the client
  commits the size it configured. Comparing committed geometry against the
  *last sent* configure would cover the class at once and let both retire; not
  taken where it was found because every window in the compositor rides that
  comparison.

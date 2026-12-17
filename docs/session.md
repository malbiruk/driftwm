# Window Suspend & Session Restore

One mechanism backs the `suspend-window` action and the four `[session]`
options: `suspend_on_close` leaves a placeholder behind on every
client-initiated close, `restore_windows` brings windows that were still open
at the last save back after a restart, and `restore_camera` and
`restore_bookmarks` restore where the canvas was framed and the bookmarks you
set.

## Suspended windows

`suspend-window` closes the target window but leaves a **suspended window** —
a compositor-drawn stand-in — at its exact canvas position and size, with the
app's name centered in it.

**A suspended window only exists for an app driftwm can relaunch.**
`suspend-window` resolves the target's `app_id` against your installed
`.desktop` entries (exact filename match, then `StartupWMClass`, then a
case-insensitive filename match); `Terminal=true` entries don't count —
relaunching one would open a bare terminal, not the app. A window with no match
still leaves one if it has an `app_id` and carries a
[relaunch command](#relaunch-commands); that stand-in is named by the `app_id`.
Otherwise there is no suspended window: the action logs why and closes the
window normally instead of leaving a placeholder that could never come back.

Every stand-in wears the same chrome: a textless title bar (the centered name
already labels it) carrying a close button. A **server-decorated** window's
stand-in reuses the bar it already had; a **client-decorated** window's
stand-in keeps its exact original footprint by shrinking the body under the
bar, and is handed the full size back when it relaunches. The close button
dismisses the stand-in — as do `close-window`, a second `suspend-window`
press, and `msg close`.

It's draggable, resizable, raisable, and focusable like any window. Pressing
`Enter` while it's focused, or clicking/tapping the centered name, relaunches
the app; while the relaunch is pending the name reads `<app> launching…`. The
new window takes over the stand-in's exact geometry and z-order slot.

It's a regular action — bind it in `[keybindings]`, `[mouse]`, `[gestures]`,
or `[touch]` like any other. The default binding is `mod+shift+q`.

A suspended window differs from a live window in two ways:

- **Excluded from Alt-Tab and focus history**, the same as a pinned widget —
  it's still focusable by hovering or clicking, but cycling and MRU never
  land on it, and neither does a taskbar's window list.
- **Unpinnable, unfullscreenable, unfittable** — `toggle-pin-to-screen`,
  `toggle-fullscreen`, `maximize-window`, `maximize-window-snapped` and `fill-window`
  no-op on it: each needs a client to configure or a screen slot to pin to.
  Two things that sound like they belong here don't. `zoom-to-fit-snapped`
  only moves the camera, so it frames a suspended window's cluster like any
  other. And a suspended window *can* be resized — `grow-window`,
  `shrink-window` and `driftwm msg resize` write its size directly, with no
  client to configure, down to a 120px floor — a floor on the visible stand-in,
  which is what a `msg resize` reply describes, so 120x120 leaves one exactly
  that big on screen.

If the window was fullscreen or screen-pinned when suspended, it's returned
to the canvas first, at its most recent windowed size.

## `suspend_on_close`

```toml
[session]
suspend_on_close = true
```

With this on, a client-initiated close converts into a suspended window
instead of the window vanishing. The compositor can't tell one client-initiated
close from another — a CSD `×` click and `Ctrl+Q` both just destroy the
toplevel — so the flag covers all of them for an eligible window: SSD `×`, CSD
`×`, an in-app quit, a shell exiting in a terminal. Widgets, dialogs (a
toplevel with a parent), and modal toplevels are never eligible — same as
`suspend-window` itself. Nor does the flag cover a splash screen or a sign-in
window [in front of its stand-in](#splash-screens-and-sign-in-windows): the
stand-in behind it is the one that stays.

Escape hatches, for closes you want to stay real closes:

- The `close-window` action, `msg close`, and a taskbar's close button all
  close for real, even with the flag on.
- Closing a suspended window (its own close button, `close-window` while it's
  focused, or `msg close`) dismisses it — it doesn't re-suspend.
- A window rule can override the flag per app:

  ```toml
  [[window_rules]]
  app_id            = "kitty"
  suspend_on_close  = false   # this terminal should always really close
  ```

> [!TIP]
> A crash leaves a suspended window too — the compositor can't tell an app
> crashing from it quitting cleanly. With `suspend_on_close` on, a crashed
> app's window and position survive, and `Enter` brings it right back.

A logout is the exception, and `restore_windows` — not this flag — is what
decides it. Windows that were still open come back only if that flag covers
them, as it does by default. Stand-ins are unaffected either way:
one that already existed is always saved and always comes back, whether an
explicit `suspend-window` or a `suspend_on_close` conversion left it there.

The stand-ins a logout's *own* closes would leave usually don't reach the file —
the compositor is being killed alongside its clients, so what survives is the
rolling save from before the logout. A staggered shutdown is the exception: a
session manager that stops app units before the compositor gives those closes
time to convert and be saved, and they come back like any other stand-in.

## `restore_windows`

```toml
[session]
restore_windows = true
```

Every eligible open window is saved as you go, about a second after the canvas
changes — pan and zoom take a longer five seconds, since a camera moves
constantly and costs little to lose. On the next launch they come back as
dormant suspended windows at the positions they were at, and you relaunch each
one same as any other suspended window (or leave it be). To have them relaunch
by themselves, see [Relaunching at session start](#relaunching-at-session-start).

Nothing extra is saved when the compositor exits, so a logout, a `kill -9` and a
crash all restore whatever that rolling save last held — up to about a second of
window motion can be lost, or five seconds of panning. Losing power is the one
case that can cost more than that: the file is never forced to disk, so a cut at
the wrong moment can leave it half-written, and a file that no longer parses is
set aside at startup and the session starts empty.

Suspended windows themselves are **always** saved and restored, regardless of
this flag; `restore_windows` only decides whether still-_open_ windows are
saved too. A splash screen or a sign-in window
[in front of its stand-in](#splash-screens-and-sign-in-windows) is not saved
beside it: the two come back as the one stand-in.

The window you had focused comes back focused, as focus on its stand-in — so it
wears a focus ring, `Enter` relaunches it, and `window_placement = "auto"` (the
default) puts your first new window beside it. The restored focus is applied
only when the stand-in is visible at launch; otherwise the canvas starts
unfocused. A focused _suspended_ window carries its focus across a restart
whether or not this flag is on.

A window rule can override the flag per app, in either direction: `false` keeps
one app off the canvas after a restart while the rest of your session comes back,
and `true` brings one app back while the flag stays off for everything else.

```toml
[[window_rules]]
app_id          = "footclient"
restore_windows = false
```

Two things to keep in mind:

- The flag is **independent of `suspend_on_close`**: that one governs closes,
  this one whether still-open windows are saved. Set *both* to `false` for an
  app that should never leave a stand-in behind.
- **Key the rule on `app_id`.** Saved records carry no title, so a `title`
  criterion narrows only what gets *saved*; on the way back the rule is read
  off `app_id` alone, and decides for every saved window of that app.

### Relaunching at session start

```toml
[session]
restore_windows = "relaunch"
```

With `"relaunch"`, windows are saved and restored exactly as with `true`, and
every restored stand-in then relaunches by itself as the session starts. The
stand-ins you made on purpose, with `suspend-window` or `suspend_on_close`,
still wait for you, unless the app had a splash screen or a sign-in window open
in front of the stand-in: it was running, so it starts again. A stand-in whose
launch brings no window back stays a stand-in and is tried again at the next
start.

Windows of one app start one after another; different apps start together. A
window that answers its relaunch takes its stand-in's place without moving the
view, and one that matches no stand-in opens like any new window.

A slow app still lands each window in its own slot, even one that ignores the
activation token: until a launch is answered, the next window of that app to
open takes its stand-in. Dialogs (a window with a parent), modal windows and
widgets are never saved, so they are passed over: one the app shows while
another of its windows is still starting leaves the slot to that window. A
window of the same app that you open yourself while its relaunch is still
starting takes the slot instead, and the app's own windows each land one slot
further along, the last one as a new window.

Some apps don't suit it; give each one a rule with `restore_windows = true`:

- An app that reopens its own windows (a browser set to restore its last
  session) ends up with extra ones, since each window gets its own launch.
- An app that takes longer than 30 seconds to open a window: its launch has
  given up by then, so its stand-in stays too, and the next start relaunches
  both.
- An app that answers a launch by handing the token to a window it already has
  moves that window from stand-in to stand-in, and one window comes back where
  there were several.

An app also listed in `autostart` opens twice, so pick one of the two.

The rule works both ways here too: `"relaunch"` for the session with a `true`
rule for the apps that should wait, or `true` for the session with a
`"relaunch"` rule for the few that should start by themselves.

```toml
[[window_rules]]
app_id          = "firefox"
restore_windows = true   # restores its own windows
```

## `restore_camera`

```toml
[session]
restore_camera = true
```

With this on, each output's camera position and zoom are restored across
restarts too, so your canvas comes back framed exactly where you left it. It's
on by default; with it off, every output starts at its centered camera.
The flag is read at launch, so flipping it mid-session takes effect on the next
launch, not immediately. (Cameras are always saved regardless, so turning it on
later restores what your session had.)

A monitor that is unplugged and plugged back in returns to the view it was left
at, whatever this flag says. Its view is saved as well, so with the flag on it
also comes back there after the next login.

## `restore_bookmarks`

```toml
[session]
restore_bookmarks = true
```

Bookmarks (named canvas points — see `[navigation.bookmarks]` and the
`go-to-bookmark` / `set-bookmark` / `move-to-bookmark` actions) are a runtime
registry seeded from config. With this on (the default), the saved registry is
overlaid on top of the config seeds at launch, so a restored bookmark wins per
name and config seeds fill the names the save lacks. With it off, the registry
resets to the config seeds on every launch, so a `set-bookmark` or `driftwm msg
bookmark` edit lasts only for the session. Like the camera flag, it's read at
launch.

## Relaunch commands

A stand-in normally relaunches from its `.desktop` entry, which reopens the bare
app — a terminal comes back as an empty shell. A **relaunch command** replaces
that `Exec=` line for one window, so a relaunch can reopen what the window held:

```bash
driftwm msg relaunch-command -- kitty --directory ~/src claude --resume abc123
```

With no command (nothing after `--`) it prints the current one, and `--clear`
removes it. A command whose first word is empty is refused, and so is an empty
`command` list sent straight to the socket.

Run from inside the window (a hook, a shell prompt), the command targets the
window whose client process is an ancestor of the caller; pass `--id` or an
`app_id` to target another window or a stand-in. The nearest such process
decides, and only a window that could become a stand-in counts, so an app's
dialogs are passed over. Where that process owns no such window (a widget) or
several (a single-instance terminal), the request is refused: pick the window
with `--id`. X11 windows all report xwayland-satellite as their client process,
so ancestry never finds one: run from inside an X11 app, the command can land
on the window the app was started from. Pass `--id` there.

`--label` keeps a short name with the command:

```bash
driftwm msg relaunch-command --label notes -- kitty nvim notes.md
```

The label belongs to the command it was set with: setting a command again
without `--label` drops it, and `--clear` removes both. Spaces around a label
are dropped, and a label of only spaces is no label. The plain output prints
the command alone; `--json` reports both, as
`{"command":["kitty","nvim","notes.md"],"label":"notes"}`, with `label` `null`
when unset.

A stand-in with a relaunch command shows it on a second, smaller line under the
app's name: the label if one is set, else the command itself. Clicking either
line relaunches. A stand-in too short for two lines shows the name alone.

The command and its label ride along everywhere the window does: they are saved
in the session file for open windows, kept on the stand-in when the window is
suspended or closed, and handed to the window that answers the relaunch (unless
the app set its own command by then). That window usually takes the stand-in's
slot; one that is already fullscreen, pinned, a widget or a dialog gets them
while the stand-in is dismissed. The activation token is still passed in the
environment, and for apps that ignore it the `app_id` fallback still matches
the new window, unless that is a dialog, a modal window or a widget. A window
with no `.desktop` entry becomes a stand-in on its command alone, named by its
`app_id`; one with neither closes for real. A session file entry whose command
is empty (a hand edit) still restores its window, which then relaunches from
its `.desktop` entry if it has one; the next save drops the empty command.

The command is run as you, from the compositor's environment — anything that can
reach the IPC socket (mode `0600`) can already run commands through `exec`, so
this adds no new access.

## The session file

The session lives at `~/.local/state/driftwm/session.json` (respects
`XDG_STATE_HOME`). Every change that belongs in it — suspending, dismissing,
relaunching, moving, resizing, changing focus — queues a write that lands ~1s
later, so a drag costs one write per second rather than one per frame. Panning
and zooming queue the same write on a ~5s delay instead, so a long pan across
the canvas costs a write every five seconds. A file written by an older driftwm
is read and converted in place; one from a *newer* version, or that fails to
parse or can't be read at all, is quarantined next to it as
`session.json.corrupt.<timestamp>` or `session.json.unreadable.<timestamp>`,
and startup continues with an empty session.

Each saved window's `position` and `size` describe its stand-in's visual frame,
the same convention as window rules and `driftwm msg state`.

## Relaunching & matching

Relaunch (`Enter`, clicking the name, or `msg relaunch`) spawns the app with an
activation token and waits for its window to come back, matching it to the
stand-in by, in order:

1. **The activation token**, if the app presents it back (most native Wayland
   toolkits do). This works whether the app maps a fresh window or — as a
   single-instance app does — forwards the token to its already-running window;
   either way that window moves into the stand-in's slot, sized to fit. Note
   that the app picks the answering window: one with several windows open that
   forwards the token to an existing sibling will have *that* sibling moved,
   abandoning its old spot.
2. **App identity**, as a fallback for apps that ignore the token: the oldest
   pending relaunch of the same app_id adopts the next window of that app_id
   to map. The fallback lasts 5 seconds after a relaunch you start. A
   relaunch at session start keeps it for as long as its launch is pending,
   up to 30 seconds. While another relaunch of the same app is pending
   beside it, its fallback, too, ends 5 seconds after it started.
   Dialogs (a toplevel with a parent), modal windows and widgets are passed
   over, since none of them is ever saved or suspended.

### Splash screens and sign-in windows

A window that can't be resized and isn't the stand-in's size, as most splash
screens and sign-in windows are, doesn't take the slot. It opens at its own size
in front of the stand-in, which waits for as long as that window is open. The
app's next window that can be resized, or is the stand-in's size, takes the slot
behind it. It is matched by app_id alone, and the 5 and 30 seconds above don't
run meanwhile; they start again once the window in front closes.

If the window in front comes to the stand-in's size by itself, as a game that
opens small does, it takes the slot too, unless you have moved it off the
stand-in.

### Limitations

- **Apps that never present the token back** and map no new window (some
  single-instance apps just focus an existing window without forwarding the
  activation token) leave nothing to adopt. The stand-in reverts to dormant
  (showing the app's name again) after about 30 seconds.
- **The app identity fallback is a capture hazard.** While it lasts, any
  window of that `app_id` but a dialog, a modal window, a widget or a
  fixed-size window of another size can be captured into the stand-in's rect —
  one you launched by hand, or the answer to a second pending relaunch of the
  same app (multiple relaunches match first-come, first-served by spawn order).
  The window that was meant for the slot then places itself normally. A splash
  screen or a sign-in window in front of the stand-in makes the fallback last as
  long as it is open, so a second window of the app goes to the slot even if you
  open it much later.
- **An app whose main window has a fixed size** and comes back at another one
  than the stand-in's is treated like a splash screen: it opens in front of the
  stand-in, which stays until you close it.
- **An app that reports a different `app_id` on relaunch** than it was
  suspended under only adopts via the activation token — the identity
  fallback won't recognize it as the same app.

## Nested sessions

A nested (winit) driftwm doesn't persist a session by default, so it can't
clobber the session file of the compositor it's running inside. Opt in with
`--session-file <path>`:

```bash
driftwm --backend winit --session-file /tmp/driftwm-nested-session.json
```

Suspended windows work within the run either way — they're on the canvas the
moment they're created, in any backend. The path is what makes them durable:
the udev backend uses the default one, and a winit run persists only with
`--session-file`.

## IPC

Suspended windows are visible and controllable over the [IPC](ipc.md) socket
too — see [IPC › Suspended windows](ipc.md#suspended-windows).

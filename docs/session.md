# Restore after a restart

<!-- description: Bring back the windows, the view and the bookmarks of the last session when driftwm starts. -->

When driftwm starts, the windows that were open last time come back as
[stand-ins](suspend.md): boxes with the app's name, at the same place and size. A click on
the name, or `Enter`, starts the app there. The view of each monitor and the bookmarks come
back too.

## Windows

<!-- settings: session.restore_windows -->

In `[session]`:

### `restore_windows`

Default: `true`

What happens at the next start with the windows that were open. They need a .desktop entry or a relaunch command. The window rule `restore_windows` sets this for one app.

- `true`: they come back as stand-ins, and each app starts on a click.
- `"relaunch"`: they come back, and the apps start by themselves.
- `false`: they don't come back.

<!-- /settings -->

Stand-ins made with `Mod+Shift+Q` or `suspend_on_close` always come back, whatever this
setting says. Those of windows that were open stay away once it is `false`. Widgets and
dialogs never come back. The window that had the focus has it again, if it is in view. The
first new window opens beside it, if its group is
[where new windows open](windows.md#where-a-new-window-opens).

This app doesn't come back:

```toml
[[window_rules]]
app_id = "footclient"
restore_windows = false
```

Use `app_id` in such a rule and not `title`, because the saved windows have no title. With
`suspend_on_close` on, an app that should never leave a stand-in also needs
`suspend_on_close = false` in its rule.

## Starting the apps too

```toml
[session]
restore_windows = "relaunch"
```

The stand-ins of windows that were open start their apps by themselves. Those from
`Mod+Shift+Q` and `suspend_on_close` still wait for a click. Windows of the same app start one after another, different apps
at the same time, and the view doesn't move. An app that opens no window leaves its
stand-in, and driftwm tries it again at the next start.

For some apps this doesn't work well. Give them a rule with `restore_windows = true`, so
that they wait for a click:

- **Apps that open their old windows by themselves,** such as a browser that restores its
  tabs. Each stand-in starts the browser once more, and there are too many windows.
- **Apps that need more than 30 seconds** to show a window. The window opens elsewhere and
  the stand-in stays, so the next start brings back both, one more each time.
- **Apps that run only once** and answer a second start with the window they have. That one
  window moves from stand-in to stand-in.

```toml
[[window_rules]]
app_id = "firefox"
restore_windows = true
```

It also works the other way: `true` in `[session]`, and `"relaunch"` in a rule for the few
apps that should start.

An app that is also in [`autostart`](autostart.md) opens twice. A window opened by hand while
the same app is still starting takes the place of a stand-in. The app's own windows then take
the places that are left, and the last one opens like any new window.

## View and bookmarks

<!-- settings: session.restore_camera, session.restore_bookmarks -->

In `[session]`:

### `restore_camera`

Default: `true`

Bring back the view of each monitor, its position and zoom.

### `restore_bookmarks`

Default: `true`

Keep bookmarks that `set-bookmark` or `msg bookmark` changed.

<!-- /settings -->

Without `restore_camera` every monitor starts at [home](bookmarks.md#home), at zoom 1.0. The
views are saved anyway, so turning it on again brings the last ones back. It is read when a
monitor connects, so a change counts at the next start. A monitor that is unplugged and plugged
in again always gets its view back.

Saved bookmarks win over those with the same name in the config. With
`restore_bookmarks = false`, every start has the ones from the config.

## When it is saved

The session is in `~/.local/state/driftwm/session.json`, or below `$XDG_STATE_HOME` if that
is set to an absolute path. driftwm saves it about a second after a window changes and five
seconds after the view moves. The `quit` action (`Mod+Ctrl+Shift+Q`) saves what is still
waiting first. It keeps the last save when a saved window has closed or a window has been
suspended since that save, so a logout that closes the apps and quits driftwm in the same
moment keeps them in the session. If driftwm crashes or is ended from outside, at most the
last second of changes is missing, or the last five seconds of moving around.

A power cut in the middle of a save can damage the file. A file that driftwm can't read, or
one from a newer version, is moved aside as `session.json.corrupt.<time>` or
`session.json.unreadable.<time>`, and the session starts empty. A file from an older version is
read and converted. The positions and sizes of the windows in it are the numbers that
`driftwm msg state` shows.

Some session managers stop the apps before driftwm at a logout. With `suspend_on_close`
those windows then count as suspended, and they wait for a click.

## In a window on another desktop

driftwm in a window saves nothing, so that it can't overwrite the session of the desktop it
runs on. `--session-file` gives it a file of its own:

```bash
driftwm --backend winit --session-file /tmp/driftwm-test.json
```

Its windows come back from that file. The view starts at home every time. Suspending works with
and without the file.

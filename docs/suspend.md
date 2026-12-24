# Suspend

<!-- description: Close an app and leave a stand-in on the canvas that starts it again in the same place. -->

https://github.com/user-attachments/assets/a91d92bd-55af-4646-8be8-81f35f8f38ca

Suspending a window closes the app and leaves a **stand-in**: a box with the app's name, at
the same place and size. It uses no memory for the app. A click on the name starts the app
again in that spot.

- **Suspend:** `Mod+Shift+Q`.
- **Start again:** click or tap the name, or press `Enter` while the stand-in has the focus.
  Until the window is there, the name reads `<app> launching…`.
- **Remove a stand-in:** its close button, `Mod+Q`, or `Mod+Shift+Q` once more.

When driftwm quits, the open windows become stand-ins too, see
[Restore after a restart](session.md).

## Which windows can be suspended

Only an app that driftwm can start again gets a stand-in. driftwm looks for the window's
`app_id`, the name that an app gives its windows, among the installed `.desktop` files.
It tries the same file name first, then `StartupWMClass`,
then the file name in upper or lower case. Entries with `Terminal=true` don't count, because
they would only open an empty terminal.

Without such a file, a window with an `app_id` and a [relaunch command](#relaunch-commands)
gets a stand-in too, with the `app_id` as its name. Any other window just closes, and the log
says why.

Widgets and dialogs never leave a stand-in, and a window with an open dialog that blocks it
can't be suspended.

## What a stand-in can do

A stand-in can be moved, resized and focused like a window, and it snaps, unless a rule has
`snap = false`. `driftwm msg resize`, `grow-window`, `shrink-window` and `zoom-to-fit-snapped` work
on it too. Three things are different:

- `Alt+Tab` leaves it out, and so do the window lists of panels.
- It can't be pinned, maximized, filled or made fullscreen.
- Its smallest size is 120 by 120 pixels, with the title bar.

It always has a title bar with a close button. The app comes back at the exact size that the
stand-in has, with the same windows above and below it. It takes the focus only if the
stand-in still has it, and the view stays. A window that was fullscreen or pinned when it was
suspended leaves its stand-in on the canvas, at the size it had before.

## Suspending on every close

With `suspend_on_close`, a window that the app closes leaves a stand-in as well. That is also
the case when the shell in a terminal ends.

<!-- settings: session.suspend_on_close -->

In `[session]`:

### `suspend_on_close`

Default: `false`

Suspend a window when the app closes it, with the × in its title bar or from inside the app. The action `close-window`, `msg close` and the close button of a taskbar still close it. The window rule `suspend_on_close` sets this for one app.

<!-- /settings -->

`Mod+Q` still closes a window for good. A window that the app closes leaves no stand-in
either in these cases:

- It is a splash screen [in front of a stand-in](#how-a-new-window-finds-its-stand-in).
- A window rule turns the setting off for its app:

  ```toml
  [[window_rules]]
  app_id = "kitty"
  suspend_on_close = false
  ```

- It closes within 30 seconds after it opened and was never clicked, typed into or moved.
  Most of these are splash screens.

An app that asks before it closes, for example about unsaved changes, has 10 seconds for it
after `Mod+Q`, `Mod+Shift+Q` or `driftwm msg close`. A window that closes later counts as
closed by the app.

> [!TIP]
> A crash looks the same as quitting, so a crashed app leaves a stand-in too, and `Enter`
> brings it back.

At a logout, [`restore_windows`](session.md#restore_windows) decides which windows come
back, not this setting.

## Relaunch commands

A stand-in starts its app from the `.desktop` file, so a terminal comes back as an empty
shell. A relaunch command brings back what ran in it:

```bash
driftwm msg relaunch-command -- kitty --directory ~/src claude --resume abc123
```

| Command | Result |
| --- | --- |
| `driftwm msg relaunch-command -- <command>` | sets the command |
| `driftwm msg relaunch-command` | prints it |
| `driftwm msg relaunch-command --clear` | removes it |
| `driftwm msg relaunch-command --label notes -- <command>` | sets it with a short name |

The stand-in shows the command, or its label, on a second line below the app's name. Setting
a new command without `--label` removes the old label.

**Which window it is for:** the one it runs in. From a shell prompt or a hook, driftwm goes
up through the parent processes to the nearest one that has a window. If that process has
several windows, or only a widget, or if no window is found, the command is refused.

To set it for another window, name that window before the `--`: by a part of its `app_id`, or
with `--id` and its number from `driftwm msg state`
(see [Choosing the window](ipc.md#choosing-the-window)):

```bash
driftwm msg relaunch-command mpv -- mpv ~/film.mkv
driftwm msg relaunch-command --id 5 -- mpv ~/film.mkv
```

From inside an X11 app, use `--id`: driftwm can't tell X11 windows apart by their process, so
the command can land on the window that the app was started from.

The command stays with the window: in the session file, on the stand-in, and on the window
that comes back, unless the app has set its own by then. It runs with the rights of the user
and the environment of driftwm. [IPC protocol](ipc-protocol.md#requests) has the JSON form.

## How a new window finds its stand-in

An app that starts again gets an activation token, a code that it hands back with its
window. A window with the token takes the stand-in's place. If the app already runs and
answers with a window it has, that window moves there and leaves its old place.

An app that ignores the token is found by its `app_id`: the next window with the same
`app_id` takes the place. This works for 5 seconds after the start, or up to 30 seconds when
driftwm started the app at [the start of the session](session.md#starting-the-apps-too). If several
stand-ins of one app are waiting, the first one that was started gets the next window. Dialogs
and widgets are skipped.

**Splash screens and sign-in windows.** A window that can't be resized and doesn't have the
size of the stand-in opens in front of it, and the stand-in waits behind it. The next window of the app
that fits takes the place, however long the sign-in lasts. A window that grows to the size of
the stand-in by itself, as some games do, takes it too, unless it was moved away. If
driftwm quits meanwhile, only the stand-in is saved, and with `restore_windows = "relaunch"`
its app starts again.

Cases where it goes wrong:

- **The app shows an old window and doesn't hand the token back.** The stand-in goes back to
  the app's name after about 30 seconds.
- **The wrong window takes the place.** Without a token, the next window of the app does,
  also one that was opened by hand. The right one then opens like any new window.
- **The main window has a fixed size** that isn't the one of the stand-in. It opens in front,
  and the stand-in stays until it is removed.
- **The app comes back with another `app_id`.** Then only the token can match it.
- **The app answers with an open window that is fullscreen, pinned or a widget.** That window
  stays where it is, and the stand-in goes away.

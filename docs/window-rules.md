# How window rules work

<!-- description: How window rules pick an app by its app_id or title, and when they count. -->

A window rule changes how certain windows look, where they open and which keys they get.

```toml
[[window_rules]]
app_id  = "kitty"
opacity = 0.85
blur    = true
```

Every rule is a `[[window_rules]]` section of its own. It names its windows by `app_id`, by
`title`, or by both, and then both have to match. What a rule can set is on these pages:

- [Placement and widgets](rules-placement.md): position, size, fullscreen, focus, monitor,
  pinning, widgets, what comes back after a restart.
- [Look](rules-look.md): title bar, transparency, blur, border, corners, shadow.
- [Keys and mouse](rules-input.md): keys that go to the app instead of driftwm, a pointer that
  stays in the window, scrolling.
- [Hiding a window](screenshots.md#hiding-a-window) from screenshots and recordings.
- [Examples](rules-examples.md): ready rules to copy.

## Finding the app_id and the title

`driftwm msg state` lists every open window with both. Only the two of each window on the
canvas:

```bash
driftwm msg --json state | \
jq '.Ok.State.windows[] | select(.is_widget == false and .suspended != true) | {app_id, title}'
```

Pinned and fullscreen windows are in the lists `pinned` and `fullscreen`. The list `layers` has
[panels and launchers](#panels-and-other-layer-surfaces).

<!-- settings: window_rules.app_id, window_rules.title -->

In each `[[window_rules]]` entry:

### `app_id`

App id of the window. For X11 apps the second name in `WM_CLASS`, such as `XTerm`.

### `title`

Title of the window when it opens.

<!-- /settings -->

## Patterns

`app_id` and `title` take three kinds of pattern:

<!-- settings: window_rules.patterns -->

| Pattern | Meaning |
| --- | --- |
| `"kitty"` | Exactly this. |
| `"steam_app_*"` | Any text in place of the *. |
| `"/^steam_app_\\d+$/"` | A regular expression between two slashes. |

<!-- /settings -->

An exact name and a pattern with `*` have to match the whole text, and `*` can stand in
several places: `"*terminal*"`. Upper and lower case matter. A regular expression matches
anywhere in the text, so `^` and `$` are needed for all of it. It can't have backreferences
or lookaround. A regular expression that doesn't compile is a mistake with a message at the
bottom of the screen. The rule stays, and its text, slashes included, is then matched like a
pattern with `*`, so in practice it matches no window.

## Several rules for one window

Every rule that matches counts, not only the first. They are read from top to bottom:

- A later rule wins for `decoration`, `opacity`, `blur`, `position`, `size`, `fullscreen`,
  `focus_on_open`, `focus_on_request`, `snap`, `resize_on_border`, `output`, `pinned_to_screen`,
  `widget`, `preserve_aspect_ratio`, `border_width`, `border_color`, `border_color_focused`,
  `corner_radius`, `shadow`, `capture`, `confine_pointer`, `scroll_factor`, `suspend_on_close`
  and `restore_windows`. `false` turns off what a rule above turned on. For `capture`, `true`
  undoes a `false` above.
- The lists of `pass_keys` and `pass_mouse` are added together, and `true` wins over a list.
  `false` empties what the rules above gave. An empty list changes nothing.

```toml
[[window_rules]]
app_id = "kitty"
blur   = true

[[window_rules]]
app_id  = "kitty"
opacity = 0.85       # the blur stays

[[window_rules]]
app_id  = "kitty"
title   = "*nvim*"
opacity = 1.0        # no transparency for this one
```

The last rule fits a window opened with `kitty --title nvim nvim`. It doesn't count when
nvim starts later in an open kitty, because the title is read when the window opens.

With `false`, a rule makes an exception from the ones above it. All Steam games but one get
every key here:

```toml
[[window_rules]]
app_id    = "steam_app_*"
pass_keys = true

[[window_rules]]
app_id    = "steam_app_413150"
pass_keys = false
```

## When a rule counts

Most of a rule is used once, when the window opens. A change in the config counts for
windows that open after it, and a window that changes its title later keeps its rules.

These are read again each time, so a change counts at once:

- `pass_keys` and `pass_mouse`, also after a change of the title.
- `suspend_on_close`, when the window closes.
- `restore_windows`, when the session is saved and when it is restored. A saved window has no
  title, so only `app_id` counts then.

Three commands change an open window until it closes, and saving the config doesn't undo them:
`driftwm msg opacity` and the actions `toggle-decoration` and `toggle-click-through`.

A window that takes the place of a [stand-in](suspend.md), the box of a suspended window,
keeps that place. `position`, `size`, `pinned_to_screen` and `fullscreen` don't count for it,
rules for its look, `capture`, `focus_on_request`, `snap`, `resize_on_border`, `confine_pointer`
and `scroll_factor` do.

## Panels and other layer surfaces

[Layer rules](layer-rules.md) are for panels, notifications, launchers and on-screen keyboards,
which aren't windows.

## When a rule doesn't work

`driftwm --check-config` prints mistakes. One misspelled field stops the whole file from loading,
see [Mistakes](config-file.md#mistakes).

`driftwm msg state` shows what the rule has to match, and the position, size and `is_widget`
that the window got. No log says which rules matched.

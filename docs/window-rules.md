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
  pinning, widgets, what comes back after a restart, the order of panels.
- [Look](rules-look.md): title bar, transparency, blur, border, corners, shadow.
- [Keys and mouse](rules-input.md): keys that go to the app instead of driftwm.
- [Examples](rules-examples.md): ready rules to copy.

## Finding the app_id and the title

`driftwm msg state` lists every open window with both. Only the two of each window on the
canvas:

```bash
driftwm msg --json state | \
jq '.Ok.State.windows[] | select(.is_widget == false and .suspended != true) | {app_id, title}'
```

Pinned and fullscreen windows are in the lists `pinned` and `fullscreen`, and panels and
launchers in the list `layers`.

<!-- settings: window_rules.app_id, window_rules.title -->

In each `[[window_rules]]` entry:

### `app_id`

App id of the window. For X11 apps the `WM_CLASS` instance, usually in lower case.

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

- A later rule wins for `decoration`, `opacity`, `position`, `size`, `fullscreen`, `pin_over_fullscreen`,
  `focus_on_open`, `output`, `border_width`, `border_color`, `border_color_focused`,
  `corner_radius`, `shadow`, `layer_order`, `suspend_on_close` and `restore_windows`.
- `pinned_to_screen`, `widget`, `blur` and `preserve_aspect_ratio` stay on when one rule has
  turned them on. `false` in another rule doesn't turn them off. For `widget`, `"movable"`
  wins over `true`.
- The lists of `pass_keys` and `pass_mouse` are added together, and `true` wins over a list.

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

## Pins over fullscreen

By default, a fullscreen window covers every pinned window on its monitor. To keep a pinned
window visible and interactive above fullscreen, add `pin_over_fullscreen = true` to its
matching rule alongside `pinned_to_screen = true`:

```toml
[[window_rules]]
app_id = "picture-in-picture"
pinned_to_screen = true
pin_over_fullscreen = true
```

Set `pin_over_fullscreen = false` or leave it out to let fullscreen cover the pin. This field
only changes pinned windows; it does not pin a window by itself.

## When a rule counts

Most of a rule is used once, when the window opens. A change in the config counts for
windows that open after it, and a window that changes its title later keeps its rules.

These are read again each time, so a change counts at once:

- `pass_keys` and `pass_mouse`, also after a change of the title.
- `suspend_on_close`, when the window closes.
- `restore_windows`, when the session is saved and when it is restored. A saved window has no
  title, so only `app_id` counts then.
- Rules for [layer surfaces](#panels-and-other-layer-surfaces), except `position`.

Two commands change an open window until it closes, and saving the config doesn't undo them:
`driftwm msg opacity` and the action `toggle-decoration`.

A window that takes the place of a [stand-in](suspend.md), the box of a suspended window,
keeps that place. `position`, `size`, `pinned_to_screen` and `fullscreen` don't count for it,
rules for its look do.

## Panels and other layer surfaces

Panels, notifications, launchers and on-screen keyboards aren't windows. They are layer
surfaces, and each has a namespace instead of an app id. Write the namespace as `app_id`. They
have no title.

```toml
[[window_rules]]
app_id        = "waybar"
corner_radius = 10
shadow        = true
border_width  = 2
```

These fields count for them, and the others do nothing:

| Field | On a layer surface |
| --- | --- |
| `opacity` | 1.0 without a rule. `[decorations]` doesn't count |
| `blur` | only above the windows, on the layers Top and Overlay |
| `border_width`, `corner_radius`, `shadow` | none without a rule. `[decorations]` doesn't count |
| `border_color` | without a rule the one of `[decorations]`. `border_color_focused` doesn't count |
| `layer_order` | the order on the same layer |
| `position` | puts it on the canvas, where it moves and zooms like a window. Read once, when it opens |

With `position`, the point is the middle of the surface, in canvas pixels with y up. When
several surfaces have the same namespace, the first takes the first matching rule with a
`position`, the second takes the second one, and so on.

## When a rule doesn't work

`driftwm --check-config` prints mistakes. One misspelled field stops the whole file from loading,
see [Mistakes](config-file.md#mistakes).

`driftwm msg state` shows what the rule has to match, and the position, size and `is_widget`
that the window got. No log says which rules matched.

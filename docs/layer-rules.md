# Rules for panels

<!-- description: Layer rules for panels, launchers and on-screen keyboards: look, order and a place on the canvas. -->

Panels, docks, launchers, notifications and on-screen keyboards aren't windows. They are layer
surfaces, and layer rules change how they look, which one is on top and where they are.

```toml
[[layer_rules]]
namespace     = "waybar"
corner_radius = 10
shadow        = true
border_width  = 2
```

Every rule is a `[[layer_rules]]` section of its own.

## Finding the namespace

`driftwm msg state` lists the namespaces of the open ones as `layers`. Surfaces on the canvas are
in a list of their own.

<!-- settings: layer_rules.namespace -->

In each `[[layer_rules]]` entry:

### `namespace`

Name that the program gives its surface, such as "waybar", or a pattern.

<!-- /settings -->

The [patterns](window-rules.md#patterns) are the ones of window rules.

## Look

<!-- settings: layer_rules.opacity, layer_rules.blur, layer_rules.border_width, layer_rules.border_color, layer_rules.corner_radius, layer_rules.shadow, layer_rules.capture -->

In each `[[layer_rules]]` entry:

### `opacity`

From 0.0 to 1.0 (default: 1.0).

### `blur`

`true` blurs what is behind the surface (default: false). This works only on the screen, on the layers Top and Overlay. There, a program that asks for blur itself gets it also with `false`.

### `border_width`

In pixels, up to 4096 (default: 0).

### `border_color`

"#rrggbb" or "#rrggbbaa" (default: `border_color` of `[decorations]`).

### `corner_radius`

In pixels, up to 4096 (default: 0).

### `shadow`

`true` or `false` (default: false).

### `capture`

`false` shows it black in screenshots, recordings and screen sharing (default: true).

<!-- /settings -->

Apart from the color of the border, nothing in `[decorations]` counts for a layer surface.
[Hiding a window](screenshots.md#hiding-a-window) says what `capture = false` hides.

## Letting clicks through

waybar is as wide as the screen, also when it draws only a few buttons. This rule gives clicks,
scrolls and touches in the gaps to the window or the canvas behind. For that, the background of the
panel has to be fully see-through:

```toml
[[layer_rules]]
namespace     = "waybar"
click_through = "transparent"
```

waybar's own style has a faint background and a line below it. This `~/.config/waybar/style.css`
takes them away. The first line, with the path on Fedora, keeps the rest of that style:

```css
@import "/etc/xdg/waybar/style.css";

window#waybar {
    background: transparent;
    border: none;
}
```

By default waybar is below the windows, with only the canvas behind it. `"layer": "top"` in its
config puts it above them.

<!-- settings: layer_rules.click_through -->

In each `[[layer_rules]]` entry:

### `click_through`

Lets the mouse, touch and pen through the surface to what is behind it.

- `"transparent"`: where the surface draws nothing.
- `false`: nowhere, the default.

<!-- /settings -->

- A shadow counts as drawn, and so does everything within 8 pixels of something drawn.
- The menus of the panel take all their clicks.
- Some panels close a menu on a click beside it, with a see-through surface over the whole screen.
  With the rule that click goes to what is behind, and the menu stays open.
- The rule does nothing for a panel that is drawn by the graphics card. Such a panel has to set its
  own click area.

## A place on the canvas

With `position` a surface moves and zooms with the canvas, like a window. It is below the windows
and above the [widgets](rules-placement.md#widgets).

<!-- settings: layer_rules.position -->

In each `[[layer_rules]]` entry:

### `position`

[x, y], puts the surface on the canvas: its middle, in canvas pixels, with y up.

<!-- /settings -->

Several surfaces can have the same namespace, such as two bars. The first one to open takes the
first rule with a `position`, the second one takes the second, and so on. The rest of such a rule
counts only for the surface that took it, and rules without a `position` count for all:

```toml
[[layer_rules]]
namespace    = "waybar"
border_width = 2            # both bars

[[layer_rules]]
namespace = "waybar"
position  = [0, 400]        # the first bar

[[layer_rules]]
namespace = "waybar"
position  = [0, -400]       # the second bar
```

A third bar opens on the screen, and every rule for `waybar` counts for its look. When a bar closes,
its rule is free again, and the next bar to open takes the first free one.

## Order of panels

Every program chooses a layer for its surface. From the bottom up they are Background, Bottom, Top
and Overlay, and the windows are between Bottom and Top. On the same layer, the surface that
opened last is on top. `layer_order` changes that, for example for an on-screen keyboard:

```toml
[[layer_rules]]
namespace   = "wvkbd"
layer_order = 10
```

<!-- settings: layer_rules.layer_order -->

In each `[[layer_rules]]` entry:

### `layer_order`

Order on the same layer. A higher number is above (default: 0).

<!-- /settings -->

On the canvas there is only one layer, and the surface that opened first is on top. A higher
`layer_order` is above there too.

## Several rules for one panel

Every rule that matches counts, from top to bottom. A later rule wins for `opacity`, `blur`,
`border_width`, `border_color`, `corner_radius`, `shadow`, `capture`, `click_through` and
`layer_order`. `false` undoes an earlier `true` or `"transparent"`, and for `capture` the other way
round.

## When a rule counts

A change in the config counts at once, also for open panels. Only `position` is read once, when
the surface opens.

## When a rule doesn't work

A [window rule](window-rules.md) doesn't count for a panel, even if its `app_id` is the namespace.
The rule has to be in `[[layer_rules]]`, where `namespace` takes the same pattern as the `app_id`.
When a panel opens and a window rule sets a look or a `position` for its name, a message at the
bottom of the screen says so.

Sometimes a window and a panel have the same name, and the rule is for the window. A layer rule
with only the `namespace` takes the message away:

```toml
[[layer_rules]]
namespace = "mixer"
```

`driftwm --check-config` prints mistakes, but not this message, because only a running driftwm
knows the names of the panels. One misspelled field stops the whole file from loading, see
[Mistakes](config-file.md#mistakes).

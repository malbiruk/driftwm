# Home and bookmarks

<!-- description: Go home or to a saved place on the canvas with one key, and save more places as bookmarks. -->

## Home

`Mod+A`, or a pinch out with 4 fingers, goes home: to the middle of the canvas, where the
first session started. The same key at home goes back to the view before.

At 100% zoom, every view that shows the middle point counts as home.

<!-- settings: navigation.home -->

In `[navigation]`:

### `home`

Default: `[0, 0]`

Home, the point that `home-toggle` goes to, in canvas pixels with y up. A monitor without a saved view starts there, or at the nearest point on a canvas with a size. A home outside a fixed `[canvas] size` gives a warning.

<!-- /settings -->

## Bookmarks

`Mod+1` to `Mod+4` go to four bookmarks, and `Mod+Shift+1` to `Mod+Shift+4` save the view
as one of them. At first they are four empty places around the middle of the canvas.

A bookmark saved this way is still there [after a restart](session.md#view-and-bookmarks). `Mod+1` in the middle of a
drag takes the window along.

More bookmarks, with any name, go into the config together with their keys:

```toml
[navigation.bookmarks]
"1" = [-1750, 1750]     # this table replaces the four, so list the ones to keep
mail = [0, 2000]

[keybindings]
"mod+e" = "go-to-bookmark mail"
"mod+shift+e" = "set-bookmark mail"
"mod+alt+shift+e" = "move-to-bookmark mail"    # sends the focused window there
```

A panel that shows workspaces over the protocol `ext-workspace-v1` lists the bookmarks in
their place. A click on one goes there. From a script, `driftwm msg bookmark` reads and
sets them.

<!-- settings: navigation.bookmarks -->

In `[navigation.bookmarks]`:

Named points on the canvas, in canvas pixels with y up, for `go-to-bookmark`, `set-bookmark`, `move-to-bookmark` and `msg bookmark`. A table in the config replaces these four, and an empty one leaves none. A bookmark is a point, without a zoom.

| Name | Position |
| --- | --- |
| `1` | `[-1750, 1750]` |
| `2` | `[1750, 1750]` |
| `3` | `[1750, -1750]` |
| `4` | `[-1750, -1750]` |

<!-- /settings -->

## Places without a window

`Mod` + arrow goes from window to window. An anchor is a point where it stops as well, for
example a corner that has only widgets.

<!-- settings: navigation.anchors -->

In `[navigation]`:

### `anchors`

Default: `[]`

Points where `focus-nearest` and `center-nearest` also stop without a window, in canvas pixels with y up. `zoom-to-fit` shows them too, and a canvas with the size "windows" includes them.

**Example: the middle and four corners**

```toml
anchors = [[0, 0], [-1750, 1750], [1750, 1750], [1750, -1750], [-1750, -1750]]
```

<!-- /settings -->

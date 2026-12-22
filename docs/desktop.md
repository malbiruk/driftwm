# Bars and shells

<!-- description: Add a panel, notifications, a launcher, a screen lock or a complete shell to driftwm. -->

https://github.com/user-attachments/assets/31c235e6-baae-4843-bb43-aca749e41f04

driftwm draws the canvas, the windows and simple title bars. The panel, notifications, lock
screen and settings are other programs.

## A complete shell

A shell is the panel, launcher, notifications, lock screen and settings in one package. This
is the easiest way to a full desktop. driftwm works with shells that draw their panels over
the protocol `wlr-layer-shell`, for example
[Noctalia](https://github.com/noctalia-dev/noctalia),
[Dux Modular Shell](https://github.com/duxlabs-dev/dux-shell) (DankMaterialShell) and
[Wayle](https://github.com/wayle-rs/wayle). They are made for many compositors, so they
don't show driftwm-specific things, such as the position on the canvas. Start the shell from
[`autostart`](autostart.md).

## The setup in extras

[`extras/`](../extras/) in the repository is a ready setup made for driftwm: a config, helper
scripts, a sheet of shortcuts, a lock screen, a launcher theme and wallpapers, and if wanted
[flotsam](https://github.com/malbiruk/flotsam), an island with a control center and
notifications. [A full desktop](getting-started.md#a-full-desktop) shows how to install
it. [Its README](../extras/README.md) lists what is in it and which programs it needs.

## Single programs

| For                           | Programs                                            |
| ----------------------------- | --------------------------------------------------- |
| Panel with a clock and a tray | waybar                                              |
| Dock                          | crystal-dock                                        |
| Notifications                 | mako, swaync                                        |
| Launcher                      | fuzzel, wofi                                        |
| Lock screen                   | swaylock                                            |
| Lock or sleep when idle       | swayidle, hypridle                                  |
| Volume and brightness popup   | swayosd                                             |
| Monitor settings              | wlr-randr, wdisplays                                |
| Wi-Fi, Bluetooth, sound       | COSMIC Settings, or nm-applet, blueman, pavucontrol |

Programs that ask for the administrator's password need a polkit agent, the program that shows
the password window, such as `lxpolkit` from LXDE.

Start these from [`autostart`](autostart.md) too, except the launcher, the lock screen and the
settings programs.

The table is a start, not a full list. More programs of each kind are on
[awesome-wayland](https://github.com/rcalixte/awesome-wayland) and on sway's list of
[useful add-ons](https://github.com/swaywm/sway/wiki/Useful-add-ons-for-sway). A program made
for one compositor only, such as a workspace list for sway, does not work on driftwm.

## Windows and bookmarks in a panel

A panel with a window list shows every window on the canvas. A click on one goes to it. A panel
with workspaces, over the protocol `ext-workspace-v1`, shows the
[bookmarks](bookmarks.md) in their place.

A [window rule](window-rules.md#panels-and-other-layer-surfaces) gives a panel round corners, a
shadow or blur. Panel modules of one's own can read the canvas from [driftwm's IPC](ipc.md).

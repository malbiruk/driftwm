"""The session variables reach what the compositor starts: a terminal from a
key binding, before and after a config reload, an autostart entry, an X
client through xwayland-satellite, and the user manager the udev backend
exports to. They live in the compositor's map for its children, not in its
own process environment, so only the real start-up path shows them."""

import pytest

pytestmark = pytest.mark.vm_only("the keys are injected in the guest")

ENV_LOG = "/tmp/rig-env"
SPAWN_KEY = "key-down leftmeta , key-down leftshift , key e , key-up leftshift , key-up leftmeta"
X_KEY = "key-down leftmeta , key-down leftshift , key x , key-up leftshift , key-up leftmeta"
SPAWN = {"keybindings": {
    "mod+shift+e": f"spawn foot --app-id rig-env sh -c 'env > {ENV_LOG}-key-$$; exec sleep 600'"}}
AUTOSTART_LOG = f"{ENV_LOG}-autostart"
X11 = {"xwayland": {"enabled": True},
       "autostart": [f"sh -c 'env > {AUTOSTART_LOG}.part && mv {AUTOSTART_LOG}.part {AUTOSTART_LOG}'"],
       "keybindings": {"mod+shift+x": "spawn xev >/dev/null"}}
MARKERS = {"XDG_SESSION_TYPE": "wayland", "XDG_CURRENT_DESKTOP": "driftwm",
           "XDG_SESSION_CLASS": "user", "XDG_SESSION_DESKTOP": "driftwm"}


def parse_env(text):
    return dict(line.split("=", 1) for line in text.splitlines() if "=" in line)


def socket(rig):
    """The live compositor's socket, as the rig finds it."""
    name = rig.sh("echo $WAYLAND_DISPLAY").strip()
    if not name.startswith("wayland-"):
        pytest.fail(f"no live socket: {name!r}")
    return name


def key_logs(rig):
    return rig.sh(f"ls {ENV_LOG}-key-* 2>/dev/null || true").split()


def spawned_env(rig):
    """The environment a terminal started by the bound key sees."""
    before = set(key_logs(rig))
    rig.inp(SPAWN_KEY)
    (log,) = rig.wait_for(lambda: [p for p in key_logs(rig) if p not in before
                                   and rig.sh(f"cat {p}").strip()],
                          "the terminal's environment", timeout=15)
    return parse_env(rig.sh(f"cat {log}"))


def session_part(env):
    return {k: env.get(k) for k in ("WAYLAND_DISPLAY", *MARKERS)}


@pytest.mark.config(SPAWN)
def test_a_terminal_from_a_key_binding_sees_the_session_before_and_after_a_reload(rig):
    rig.sh(f"rm -f {ENV_LOG}-key-*")
    want = {"WAYLAND_DISPLAY": socket(rig), **MARKERS}

    first = spawned_env(rig)
    rig.wait_window(app_id="rig-env")
    rig.reload(rig.config)
    second = spawned_env(rig)

    assert session_part(first) == want
    assert session_part(second) == want


def test_the_user_manager_holds_the_display_the_compositor_exported(rig):
    rig.sh("systemctl --user unset-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP "
           "XDG_SESSION_DESKTOP XDG_SESSION_TYPE")
    gone = parse_env(rig.sh("systemctl --user show-environment"))
    if "WAYLAND_DISPLAY" in gone:
        pytest.fail("the user manager kept WAYLAND_DISPLAY through unset-environment")

    rig.start(rig.config)

    env = parse_env(rig.sh("systemctl --user show-environment"))
    assert env.get("WAYLAND_DISPLAY") == socket(rig)
    assert env.get("XDG_CURRENT_DESKTOP") == "driftwm"


@pytest.mark.config(X11)
def test_an_autostart_entry_sees_the_session_and_an_x_client_maps(rig):
    rig.need("xwayland-satellite", "xev")
    # An earlier run's file would answer for this one: start again without it.
    rig.sh(f"rm -f {AUTOSTART_LOG}")
    rig.start(rig.config)
    want = {"WAYLAND_DISPLAY": socket(rig), **MARKERS}

    autostart = parse_env(rig.wait_for(lambda: rig.sh(f"cat {AUTOSTART_LOG} 2>/dev/null || true"),
                                       "the autostart entry's environment", timeout=20))
    rig.inp(X_KEY)

    assert session_part(autostart) == want
    assert autostart.get("DISPLAY", "").startswith(":"), autostart.get("DISPLAY")
    # xev names no class, so it is known by its title.
    window = rig.wait_for(lambda: next((w for w in rig.windows() if w["title"] == "Event Tester"
                                        and w["size"][0] > 20), None),
                          "xev's window", timeout=30)
    assert window["size"][1] > 20

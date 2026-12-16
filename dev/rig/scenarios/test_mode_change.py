"""An output's mode changed with wlr-randr reaches the surfaces on it at once: a
fullscreen window and a bar are configured to the new size, and so is a lock
screen."""

import re

import pytest

pytestmark = pytest.mark.vm_only("virtual heads, and wlr-randr drives the guest's display")

NEW_SIZE = (1280, 720)
LAYER_CONFIGURE = re.compile(r"zwlr_layer_surface_v1#\d+\.configure\(\d+, (\d+), (\d+)\)")
TOPLEVEL_CONFIGURE = re.compile(r"xdg_toplevel#\d+\.configure\((\d+), (\d+), ")
BUFFER = re.compile(r"wl_shm_pool#\d+\.create_buffer\(new id wl_buffer#\d+, \d+, (\d+), (\d+), ")
LOCK_CONFIGURE = re.compile(r"ext_session_lock_surface_v1#\d+\.configure\(\d+, (\d+), (\d+)\)")
CURRENT_MODE = re.compile(r"^\s+(\d+)x(\d+) px, [\d.]+ Hz.*\bcurrent\)", re.M)


def log_matches(rig, log, pattern):
    return [tuple(map(int, m)) for m in pattern.findall(rig.sh(f"cat {log} 2>/dev/null || true"))]


def set_mode(rig, size):
    rig.sh(f"wlr-randr --output Virtual-1 --custom-mode {size[0]}x{size[1]}@60")


def current_mode(rig):
    return [tuple(map(int, m)) for m in CURRENT_MODE.findall(rig.sh("wlr-randr"))]


def output_size(rig):
    return tuple(rig.state()["outputs"][0]["size"])


def test_a_mode_change_configures_a_fullscreen_window_and_a_bar_to_the_new_size(rig):
    rig.need("kitten", "wlr-randr")
    bar_log, window_log = "/tmp/rig-panel.log", "/tmp/rig-fullscreen.log"
    rig.sh(f"rm -f {bar_log} {window_log}; WAYLAND_DEBUG=1 setsid -f kitten panel --edge=top "
           f"--lines=1 sleep 600 > {bar_log} 2>&1")
    rig.wait_for(lambda: rig.state()["layers"], "the bar", timeout=20)
    rig.sh(f"WAYLAND_DEBUG=1 setsid -f foot --app-id rig-fullscreen sleep 600 > {window_log} 2>&1")
    window = rig.wait_window(app_id="rig-fullscreen")
    rig.msg("focus", "--id", window["id"])
    rig.msg("action", "toggle-fullscreen")
    rig.wait_for(lambda: rig.state()["fullscreen"], "the window in fullscreen")
    first_bar = rig.wait_for(lambda: log_matches(rig, bar_log, LAYER_CONFIGURE), "the bar's size")
    first_window = rig.wait_for(lambda: log_matches(rig, window_log, TOPLEVEL_CONFIGURE),
                                "the window's size")

    set_mode(rig, NEW_SIZE)
    rig.wait_for(lambda: output_size(rig) == NEW_SIZE, "the new output size")
    bar = rig.wait_for(lambda: log_matches(rig, bar_log, LAYER_CONFIGURE)[len(first_bar):],
                       "a bar configure after the change")
    configured = rig.wait_for(
        lambda: log_matches(rig, window_log, TOPLEVEL_CONFIGURE)[len(first_window):],
        "a window configure after the change")
    rig.wait_for(lambda: NEW_SIZE in log_matches(rig, window_log, BUFFER),
                 "a buffer at the new size from the window")

    assert first_bar[-1][0] == 1920
    assert first_window[-1] == (1920, 1080)
    assert bar[-1][0] == NEW_SIZE[0]
    assert configured[-1] == NEW_SIZE
    assert [f["id"] for f in rig.state()["fullscreen"]] == [window["id"]]
    assert current_mode(rig) == [NEW_SIZE]


def test_a_lock_screen_is_configured_to_the_new_mode_size(rig):
    rig.need("swaylock", "wlr-randr")
    log = "/tmp/rig-swaylock.log"
    mark = rig.log_mark()
    rig.sh(f"rm -f {log}; WAYLAND_DEBUG=1 setsid -f swaylock -c 000000 > {log} 2>&1")
    rig.wait_for(lambda: any("Session lock confirmed" in l for l in rig.log_since(mark)),
                 "the lock", timeout=15)
    first = rig.wait_for(lambda: log_matches(rig, log, LOCK_CONFIGURE), "the first configure")

    try:
        set_mode(rig, NEW_SIZE)
        configures = rig.wait_for(
            lambda: (c := log_matches(rig, log, LOCK_CONFIGURE))[len(first):] and c,
            "a configure after the change", timeout=10)
    finally:
        rig.sh("pkill -x swaylock; true", check=False)

    assert first == [(1920, 1080)]
    assert configures[-1] == NEW_SIZE
    assert output_size(rig) == NEW_SIZE

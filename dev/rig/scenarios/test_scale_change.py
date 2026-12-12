"""An output's scale changed by a config reload reaches the surfaces anchored
to it at once: a bar hears the new preferred scale, and a lock screen is
configured to the output's new logical size and still unlocks."""

import re

import pytest
from conftest import merge

pytestmark = pytest.mark.vm_only("virtual heads, and the password is typed in the guest")

SCALED = {"outputs": [{"name": "Virtual-1", "scale": 1.5}]}
# The protocol counts fractional scales in 120ths.
PREFERRED = re.compile(r"wp_fractional_scale_v1#\d+\.preferred_scale\((\d+)\)")
LOCK_CONFIGURE = re.compile(r"ext_session_lock_surface_v1#\d+\.configure\(\d+, (\d+), (\d+)\)")
# Letters only: the input tool types those. Set for the session user in the
# guest, whose password is otherwise locked, so swaylock can unlock.
PASSWORD = "rigpass"


def log_matches(rig, log, pattern):
    return pattern.findall(rig.sh(f"cat {log} 2>/dev/null || true"))


def test_a_bar_hears_the_new_scale_when_a_reload_changes_it(rig):
    # The guest's waybar (GTK 3) binds no wp_fractional_scale_manager_v1, so
    # it is never told a preferred scale; kitty's panel is a bar that is.
    rig.need("kitten")
    log = "/tmp/rig-panel.log"
    rig.sh(f"rm -f {log}; WAYLAND_DEBUG=1 setsid -f kitten panel --edge=top --lines=1 "
           f"sleep 600 > {log} 2>&1")
    rig.wait_for(lambda: rig.state()["layers"], "the bar", timeout=20)
    told = rig.wait_for(lambda: log_matches(rig, log, PREFERRED), "the bar's first scale",
                        timeout=10)

    rig.reload(merge(rig.config, SCALED))

    later = rig.wait_for(lambda: log_matches(rig, log, PREFERRED)[len(told):],
                         "a scale told after the reload", timeout=10)
    assert told[-1] == "120"
    assert later[-1] == "180"


def test_a_lock_screen_is_configured_to_the_new_size_and_unlocks_after(rig):
    rig.need("swaylock")
    rig.run("sh", "--root", f"echo drift:{PASSWORD} | chpasswd")
    wev = rig.wev()
    log = "/tmp/rig-swaylock.log"
    mark = rig.log_mark()
    rig.sh(f"rm -f {log}; WAYLAND_DEBUG=1 setsid -f swaylock -c 000000 > {log} 2>&1")
    rig.wait_for(lambda: any("Session lock confirmed" in l for l in rig.log_since(mark)),
                 "the lock", timeout=15)
    first = rig.wait_for(lambda: log_matches(rig, log, LOCK_CONFIGURE), "the first configure")

    rig.reload(merge(rig.config, SCALED))
    configures = rig.wait_for(lambda: (c := log_matches(rig, log, LOCK_CONFIGURE))[len(first):]
                              and c, "a configure after the reload", timeout=10)

    since = wev.mark()
    rig.inp(" , ".join(["key esc", *(f"key {c}" for c in PASSWORD), "key enter"]))
    rig.wait_for(lambda: any("Session unlocked" in l for l in rig.log_since(mark)), "the unlock",
                 timeout=15)
    rig.wait_for(lambda: rig.window(wev.id)["is_focused"], "the keyboard back at wev")
    rig.inp("key a")
    typed = rig.wait_for(lambda: ("a", False) in (k := wev.keys(since=since)) and k,
                         "a plain key at wev after the unlock")

    assert first == [("1920", "1080")]
    assert configures[-1] == ("1280", "720")
    assert rig.state()["outputs"][0]["size"] == [1280, 720]
    assert typed == [("a", True), ("a", False)]

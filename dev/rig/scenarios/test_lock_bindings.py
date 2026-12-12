"""Keys under a real swaylock: a `spawn-locked` binding runs while the session
is locked, a plain `spawn` and an action binding do not, and once swaylock
unlocks on its password every key works as before with none stuck."""

import time

import pytest

pytestmark = pytest.mark.vm_only("the keys and the password are injected in the guest")

LOCKED_LOG = "/tmp/rig-spawn-locked"
PLAIN_LOG = "/tmp/rig-spawn-plain"
# Letters only: the input tool types those. Set for the session user in the
# guest, whose password is otherwise locked, so swaylock can unlock.
PASSWORD = "rigpass"
LOCKED_KEY = "key-down leftmeta , key-down leftshift , key e , key-up leftshift , key-up leftmeta"
PLAIN_KEY = "key-down leftmeta , key-down leftshift , key u , key-up leftshift , key-up leftmeta"
# mod+minus is zoom-out by default.
ZOOM_KEY = "key-down leftmeta , key minus , key-up leftmeta"
BINDINGS = {"keybindings": {
    "mod+shift+e": f"spawn-locked sh -c 'echo run >> {LOCKED_LOG}'",
    "mod+shift+u": f"spawn sh -c 'echo run >> {PLAIN_LOG}'"}}


def runs(rig, log):
    return rig.sh(f"cat {log} 2>/dev/null || true").split().count("run")


def logged(rig, mark, text):
    return any(text in line for line in rig.log_since(mark))


@pytest.mark.config(BINDINGS)
def test_only_spawn_locked_keys_run_under_swaylock_and_all_keys_work_after_unlock(rig):
    rig.need("swaylock")
    rig.run("sh", "--root", f"echo drift:{PASSWORD} | chpasswd")
    rig.sh(f"rm -f {LOCKED_LOG} {PLAIN_LOG}")
    wev = rig.wev()
    rig.settle(rig.zoom)
    zoom0 = rig.zoom()

    mark = rig.log_mark()
    rig.spawn(["swaylock", "-c", "000000"])
    rig.wait_for(lambda: logged(rig, mark, "Session lock confirmed"), "the lock", timeout=15)
    rig.inp(f"{LOCKED_KEY} , {PLAIN_KEY} , {ZOOM_KEY}")
    rig.wait_for(lambda: runs(rig, LOCKED_LOG) == 1, "the spawn-locked command", timeout=5)
    # The plain spawn and the zoom had as long as the locked spawn to show.
    time.sleep(0.5)
    locked = (runs(rig, LOCKED_LOG), runs(rig, PLAIN_LOG), rig.zoom())

    since = wev.mark()
    # Esc empties swaylock's buffer of the keys typed at it above.
    rig.inp(" , ".join(["key esc", *(f"key {c}" for c in PASSWORD), "key enter"]))
    rig.wait_for(lambda: logged(rig, mark, "Session unlocked"), "the unlock", timeout=15)
    rig.wait_for(lambda: rig.window(wev.id)["is_focused"], "the keyboard back at wev")
    rig.inp("key a")
    typed = rig.wait_for(lambda: ("a", False) in (k := wev.keys(since=since)) and k,
                         "a plain key at wev after the unlock")
    rig.inp(f"{LOCKED_KEY} , {PLAIN_KEY} , {ZOOM_KEY}")
    rig.wait_for(lambda: runs(rig, LOCKED_LOG) == 2 and runs(rig, PLAIN_LOG) == 1,
                 "both commands after the unlock", timeout=5)
    zoomed = rig.settle(rig.zoom)

    assert locked == (1, 0, zoom0), "under the lock: (spawn-locked, spawn, zoom)"
    # wev saw nothing typed at swaylock, and the plain key arrives unshifted.
    assert typed == [("a", True), ("a", False)]
    assert zoomed < zoom0

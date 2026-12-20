"""Keys under a real swaylock: a `spawn-locked` binding runs while the session
is locked, a plain `spawn` and an action binding do not, and once swaylock
unlocks on its password every key works as before with none stuck; a
`switch-layout` key binding runs under the lock and swaylock takes its password
in the new layout, and a Caps Lock bound to it leaves swaylock's Caps Lock state
in step with the compositor's."""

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


def lock_and_wait(rig):
    rig.need("swaylock")
    rig.run("sh", "--root", "echo drift:lazy | chpasswd")
    mark = rig.log_mark()
    rig.spawn(["swaylock", "-c", "000000"])
    rig.wait_for(lambda: logged(rig, mark, "Session lock confirmed"), "the lock", timeout=15)
    return mark


def type_password_and_unlock(rig, mark, keys):
    rig.inp(" , ".join([*(f"key {k}" for k in keys), "key enter"]))
    rig.wait_for(lambda: logged(rig, mark, "Session unlocked"), "the unlock", timeout=15)


LAYOUTS = {"input": {"keyboard": {"layout": "us,de"}}}


@pytest.mark.config({**LAYOUTS, "keybindings": {"ctrl+space": "switch-layout next"}})
def test_switch_layout_key_runs_under_swaylock_which_takes_the_password_in_the_new_layout(rig):
    mark = lock_and_wait(rig)
    assert rig.state()["layout_short"] == "us"

    rig.inp("key-down leftctrl , key space , key-up leftctrl")
    rig.wait_for(lambda: rig.state()["layout_short"] == "de", "the second layout")

    # German swaps y and z: the keys are named by their US position. No Esc
    # first, which would hide a space that reached swaylock.
    type_password_and_unlock(rig, mark, ["l", "a", "y", "z"])


@pytest.mark.config({**LAYOUTS, "keybindings": {"Caps_Lock": "switch-layout next"}})
def test_caps_lock_bound_to_switch_layout_leaves_swaylock_with_caps_lock_off(rig):
    mark = lock_and_wait(rig)

    rig.inp("key capslock")
    rig.wait_for(lambda: rig.state()["layout_short"] == "de", "the second layout")
    rig.inp("key capslock")
    rig.wait_for(lambda: rig.state()["layout_short"] == "us", "the first layout again")

    # With Caps Lock on in swaylock this reads LAZY.
    type_password_and_unlock(rig, mark, "lazy")

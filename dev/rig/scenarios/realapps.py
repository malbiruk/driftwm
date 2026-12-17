"""Programs people use, for the test_app_* scenarios: they come from the rig's
disk of real apps (dev/rig/apps.yaml) and run through rig-app. Each run gets a
new, empty home, so no scenario meets what another one saved."""

import shlex

import pytest
from conftest import BASE_CONFIG, HOMES, merge

DISK = "/opt/rig-apps"
PROVISION = "dev/rig/rig down, then dev/rig/rig provision --apps, then dev/rig/rig up"
VM_ONLY = pytest.mark.vm_only("the real apps are on a disk of the VM's own")
# What a client killed over a protocol error leaves in the compositor's log.
KILLED = " disconnected: "
BUTTON = r"wl_pointer#[0-9]+\.button\("
KEYBOARD_IN = r"wl_keyboard#[0-9]+\.enter\("
KEY = r"wl_keyboard#[0-9]+\.key\("


def need_disk(rig):
    if rig.sh(f"test -f {DISK}/etc/rig-apps && echo yes || echo no").strip() != "yes":
        pytest.skip(f"this VM has no disk of real apps: {PROVISION}")


class App:
    """A program run by rig-app, with its output and its Wayland messages in
    `log`. `home` is the HOME it ran with."""

    def __init__(self, rig, name, files=None):
        need_disk(rig)
        self.rig, self.name = rig, name
        self.home = f"{HOMES}/{name}"
        self.log = f"{self.home}/output.log"
        # Only one per app is kept: they would fill the guest's /tmp.
        rig.sh(f"rm -rf {self.home} && mkdir -p {self.home}")
        for path, text in (files or {}).items():
            rig.put(f"{self.home}/{path}", text)
        self.mark = rig.log_mark()

    def start(self, *argv, **env):
        pairs = {"HOME": self.home, "WAYLAND_DEBUG": "client", **env}
        command = shlex.join(["env", *(f"{k}={v}" for k, v in pairs.items()), "rig-app", *argv])
        self.rig.sh(f"cd {self.home} && setsid -f {command} > {self.log} 2>&1")
        return self

    def run(self, *argv):
        """Another command in the same home, to its end; returns its output."""
        return self.rig.sh(shlex.join(["env", f"HOME={self.home}", "rig-app", *argv]))

    def lines(self, pattern):
        """The lines of the log that match `pattern`, an extended regex."""
        return self.rig.sh(f"grep -aE -- {shlex.quote(pattern)} {self.log} || true").splitlines()

    def wait_line(self, pattern, what, timeout=20, **kwargs):
        return self.rig.wait_for(lambda: self.lines(pattern), f"{what} in {self.name}'s log",
                                 timeout, **kwargs)

    def assert_no_protocol_error(self):
        """Neither side broke the protocol: driftwm disconnected no client
        since the app began, and no error event reached the app."""
        killed = [line for line in self.rig.log_since(self.mark) if KILLED in line]
        assert killed == [], "driftwm disconnected a client:\n" + "\n".join(killed)
        errors = self.lines(r"wl_display#1\.error\(|[Pp]rotocol error")
        assert errors == [], f"{self.name} got a protocol error:\n" + "\n".join(errors)


def type_text(rig, text):
    rig.inp(" , ".join(f"key {letter}" for letter in text))


def layers(rig):
    return rig.state()["layers"]


def wait_layer(rig, name, shown=True, timeout=20):
    """Until a layer surface of that namespace is there, or is gone."""
    return rig.wait_for(lambda: (name in layers(rig)) == shown,
                        f"layer {name} {'shown' if shown else 'gone'}", timeout)


def assert_escape_closes(rig, app, name, show):
    """Layer surface `name` opens on `show()`, gets the keyboard, and goes on
    Escape."""
    enters = len(app.lines(KEYBOARD_IN))
    show()
    wait_layer(rig, name)
    rig.wait_for(lambda: len(app.lines(KEYBOARD_IN)) > enters, f"{name} with the keyboard")
    rig.inp("key esc")
    wait_layer(rig, name, shown=False)


def assert_mod_drag_pans(rig, x, y):
    """Super and a drag from (x, y) on the screen move the canvas with the
    pointer."""
    rig.inp(f"goto {x} {y}")
    before, start, zoom = rig.settle(rig.camera), rig.cursor(), rig.zoom()
    # A rest before the release, so the canvas does not coast.
    rig.inp("key-down leftmeta , down left , move 120 80 --steps 10 --ms 200 , sleep 0.2 , "
            "up left , key-up leftmeta")
    after, end = rig.settle(rig.camera), rig.cursor()
    right, down = (end["x"] - start["x"]) / zoom, (end["y"] - start["y"]) / zoom
    if right < 50 or down < 50:
        pytest.fail(f"setup: the pointer moved only {right}, {down}")
    assert after == pytest.approx((before[0] - right, before[1] + down), abs=1)


def assert_mod_scroll_zooms(rig, x, y):
    rig.inp(f"goto {x} {y}")
    before = rig.settle(rig.zoom)
    rig.inp("key-down leftmeta , scroll 2 , key-up leftmeta")
    after = rig.settle(rig.zoom)
    assert after != before, f"the zoom stayed at {before}"


def type_into(app, wid):
    """A `typed` for smoke: a click and some keys, seen arriving in the
    client's own Wayland messages."""

    def typed(text):
        buttons, keys = (len(app.lines(event)) for event in (BUTTON, KEY))
        app.rig.inp(f"goto-window {wid} , click left")
        app.rig.wait_for(lambda: len(app.lines(BUTTON)) >= buttons + 2, "the click at the app")
        type_text(app.rig, text)
        app.rig.wait_for(lambda: len(app.lines(KEY)) >= keys + 2 * len(text), "the keys at the app")

    return typed


def smoke(rig, wid, typed):
    """What a window's user does in the first minute: a click and some typing,
    then move, resize, fit, fullscreen and close. `typed(text)` does the
    first two and waits until the app has them."""
    rig.msg("focus", "--id", wid)
    rig.wait_for(lambda: rig.window(wid)["is_focused"], "the window focused")
    rig.msg("camera", "--", *rig.window(wid)["position"])
    rig.settle(rig.camera)
    typed("rig")

    (x, y), (width, height) = rig.window(wid)["position"], rig.window(wid)["size"]
    rig.msg("move", "--id", wid, "--", x + 100, y - 60)
    moved = rig.settle(lambda: rig.window(wid))
    assert moved["position"] == pytest.approx([x + 100, y - 60], abs=1)

    # Larger, as every app allows that.
    size = [width + 60, height + 40]
    rig.msg("resize", "--id", wid, *size)
    rig.wait_for(lambda: rig.window(wid)["size"] == size, "the new size")
    before = rig.settle(lambda: rig.window(wid))
    for action, entered in (("fit-window", lambda: rig.window(wid)["mode"] == "Fit"),
                            ("toggle-fullscreen", lambda: any(
                                w["id"] == wid for w in rig.state()["fullscreen"]))):
        rig.msg("action", action)
        rig.wait_for(entered, action)
        rig.settle(rig.state)
        rig.msg("action", action)
        rig.wait_for(lambda: (w := rig.window(wid)) and (w["position"], w["size"], w["mode"])
                     == (before["position"], before["size"], "Normal"), f"back from {action}")

    rig.msg("close", "--id", wid)
    rig.wait_for(lambda: rig.window(wid) is None, "the window closed")


@pytest.fixture
def shared_buffers(rig):
    """A compositor whose clients can hand it dmabufs, as on a real GPU: the
    VM's render node cannot allocate any, its display node can, so for this
    test the render node's path leads there."""
    node = "/dev/dri/renderD128"
    rig.run("sh", "--root", f"mv {node} {node}.real && cp -a /dev/dri/card0 {node}")
    try:
        rig.start(rig.config)
        yield
    finally:
        rig.run("sh", "--root", f"mv -f {node}.real {node}")


# The least that makes a display for the kernel's virtual display driver.
VKMS = """set -e
modprobe vkms create_default_dev=0
cd /sys/kernel/config/vkms
if [ ! -d rig ]; then
    mkdir rig rig/planes/p rig/crtcs/c rig/encoders/e rig/connectors/o
    echo 1 >rig/planes/p/type
    ln -s $PWD/rig/crtcs/c rig/planes/p/possible_crtcs/
    ln -s $PWD/rig/crtcs/c rig/encoders/e/possible_crtcs/
    ln -s $PWD/rig/encoders/e rig/connectors/o/possible_encoders/
fi
echo 1 >rig/enabled
"""


@pytest.fixture
def virtual_gpu(rig):
    """A compositor on the kernel's virtual display driver (vkms) and its one
    display of 1024x768. Clients can allocate buffers of any format there,
    where the VM's own display takes only 32 bits a pixel."""
    rig.run("sh", "--root", VKMS)
    try:
        card = rig.sh("basename /sys/devices/faux/rig/drm/card*").strip()
        rig.start(merge(rig.config, {"backend": {"render_gpu": f"/dev/dri/{card}",
                                                 "gpus": "render"}}))
        yield
    finally:
        rig.start(BASE_CONFIG)
        rig.run("sh", "--root", "echo 0 >/sys/kernel/config/vkms/rig/enabled")

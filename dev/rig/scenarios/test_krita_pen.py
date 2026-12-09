import os
import select
import struct
import subprocess
import time
from pathlib import Path

import pytest
from conftest import RIG, WaitTimeout
from pixels import read_ppm

pytestmark = pytest.mark.vm_only("the pen is fake-pen's uinput device, and no injected input "
                                 "reaches real hardware")

TABLET = {"input": {"tablet": {"map_to_output": "Virtual-1"}}}
APPIMAGE_HELP = ("set RIG_KRITA_APPIMAGE to krita-6.0.5-x86_64.AppImage (the version tested) "
                 "from download.kde.org")
MOUNT = "/opt/krita"
# A stroke 300 px long leaves about 900 dark pixels, the pen's cursor ring alone about 74.
PAINTED = 300


def appimage_offset(path):
    """Where the squashfs starts: the end of the AppImage's ELF section table."""
    with open(path, "rb") as f:
        header = f.read(0x40)
    shoff, = struct.unpack_from("<Q", header, 0x28)
    shentsize, shnum = struct.unpack_from("<HH", header, 0x3A)
    return shoff + shentsize * shnum


def install_krita(rig):
    host = os.environ.get("RIG_KRITA_APPIMAGE")
    if not host or not Path(host).is_file():
        pytest.skip(f"no Krita AppImage: {APPIMAGE_HELP}")
    guest_home = rig.sh("echo $HOME").strip()
    guest = f"{guest_home}/krita.AppImage"
    size = Path(host).stat().st_size
    if rig.sh(f"stat -c %s {guest} 2>/dev/null || echo 0").strip() != str(size):
        with open(host, "rb") as f:
            subprocess.run([str(RIG), "sh", f"cat > {guest}"], stdin=f, check=True, timeout=600)
    rig.run("sh", "--root", f"mountpoint -q {MOUNT} || {{ mkdir -p {MOUNT} && "
            f"mount -o loop,ro,offset={appimage_offset(host)} {guest} {MOUNT}; }}")
    return guest


def launch_krita(rig, guest):
    rig.sh("rm -f ~/.krita-*autosave* ~/krita-*autosave* /tmp/.krita-*autosave* "
           "/tmp/krita-*autosave*")
    # Without APPDIR, Krita's bundled Python dies at start.
    rig.sh(f"APPDIR={MOUNT} APPIMAGE={guest} QT_QPA_PLATFORM=wayland WAYLAND_DEBUG=client "
           f"setsid -f {MOUNT}/AppRun > /tmp/krita.log 2>&1")
    # A splash may show first.
    rig.wait_for(lambda: [w["title"] for w in rig.windows()] == ["Krita"],
                 "Krita's main window", 180, interval=1, error=WaitTimeout)
    time.sleep(4)


def new_document(rig, size):
    rig.inp(f"goto {size[0] // 2} {size[1] // 2}")
    # On a fresh profile Krita replaces its main window once it has finished
    # starting, and a shortcut sent before that is lost.
    for attempt in range(4):
        rig.inp("key-down leftctrl , key n , key-up leftctrl")
        try:
            rig.wait_for(lambda: any(w["title"].startswith("Create new document")
                                     for w in rig.windows()),
                         "the new document dialog", 15, interval=1, error=WaitTimeout)
            break
        except WaitTimeout:
            if attempt == 3:
                raise
    time.sleep(2)
    rig.inp("key enter")
    rig.wait_for(lambda: len(rig.windows()) == 1,
                 "the dialog to close", 60, interval=1, error=WaitTimeout)
    time.sleep(4)


class Pen:
    """fake-pen's repl: one pen kept in proximity across commands."""

    def __init__(self):
        self.proc = subprocess.Popen([str(RIG), "sh", "python3 /mnt/scripts/fake-pen --settle 2 repl"],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                                     bufsize=1)
        try:
            self.read(60)
        except BaseException:
            self.proc.kill()
            raise

    def read(self, timeout=60):
        ready, _, _ = select.select([self.proc.stdout], [], [], timeout)
        if not ready:
            raise WaitTimeout(f"the pen did not answer in {timeout} s")
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError("the pen exited")
        return line.strip()

    def send(self, command):
        self.proc.stdin.write(command + "\n")
        self.proc.stdin.flush()

    def expect_ok(self, command):
        answer = self.read()
        if answer != "ok":
            raise RuntimeError(f"pen {command!r}: {answer}")

    def __call__(self, command):
        self.send(command)
        self.expect_ok(command)

    def close(self):
        try:
            self.proc.stdin.close()
            self.proc.wait(timeout=20)
        except Exception:
            self.proc.kill()


def stroke(pen, start, end):
    pen(f"move {start} 0.3")
    pen("hold 0.3")
    pen("down")
    pen("hold 0.1")
    pen(f"move {end} 0.5")
    pen("up")
    pen("hold 0.4")


def ink(rig, name, y, x0, x1):
    """Dark pixels in a band around row `y` of a fresh shot."""
    try:
        image = read_ppm(rig.shot(name).read_bytes())
    except AssertionError as error:
        # read_ppm asserts on a bad file, which must not pass for the pinned bug.
        raise RuntimeError(f"unreadable shot {name}: {error}") from error
    count = 0
    for row in range(y - 20, y + 20):
        pixels = image.row(row, x0 - 10, x1 + 10)
        count += sum(1 for i in range(0, len(pixels), 3) if max(pixels[i:i + 3]) < 160)
    return count


@pytest.mark.seconds(600)
@pytest.mark.config(TABLET)
def test_a_pen_stroke_after_the_pen_was_held_still_paints_in_krita(rig):
    guest = install_krita(rig)
    width, height = rig.state()["outputs"][0]["size"]
    x0, x1 = round(width * 0.365), round(width * 0.52)
    y_a, y_b = round(height * 0.37), round(height * 0.51)

    def point(x, y):
        return f"{x / width:.5f},{y / height:.5f}"

    pen = None
    try:
        launch_krita(rig, guest)
        new_document(rig, (width, height))
        # Off Krita: with the pointer over it, the first stroke would already fail.
        rig.inp("goto 40 40")
        before_a = ink(rig, "krita-before-a.ppm", y_a, x0, x1)
        before_b = ink(rig, "krita-before-b.ppm", y_b, x0, x1)
        pen = Pen()
        pen(f"in {point(x0 - 40, y_a)}")
        pen("hold 0.6")
        stroke(pen, point(x0, y_a), point(x1, y_a))
        time.sleep(1.5)
        first = ink(rig, "krita-a.ppm", y_a, x0, x1) - before_a
        if first <= PAINTED:
            pytest.fail(f"the first stroke did not paint (ink delta {first}): Krita is not "
                        "taking the pen at all")

        # Held still, the pen drops out of proximity after 50 ms.
        pen.send("pause 1.0")
        time.sleep(0.3)
        rig.inp("key-down leftctrl , key z , key-up leftctrl")
        pen.expect_ok("pause 1.0")
        pen("hold 1.0")
        time.sleep(1.0)
        if ink(rig, "krita-undone.ppm", y_a, x0, x1) - before_a > PAINTED:
            pytest.fail("Ctrl+Z did not reach Krita: its first stroke is still there")

        stroke(pen, point(x0, y_b), point(x1, y_b))
        time.sleep(1.5)
        second = ink(rig, "krita-b.ppm", y_b, x0, x1) - before_b
        pen("out")
    finally:
        if pen:
            pen.close()
        rig.sh("pkill -x krita; true", check=False)

    assert second > PAINTED, f"the second stroke painted nothing (ink delta {second})"

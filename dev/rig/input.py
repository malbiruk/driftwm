#!/usr/bin/env python3
"""Inject real input into driftwm inside the rig VM.

Creates /dev/uinput devices, so libinput sees genuine hardware and every
event takes the path a real device takes. It refuses to create a device
anywhere but the rig guest: never run it on your own machine, where it would
type into your session (dev/docs/rig.md). Run it through `dev/rig/rig input`.

    input.py [--dry-run] [--settle S] [--max-seconds N] OP [args] , OP [args] , ...
    input.py [--dry-run] [--settle S] [--max-seconds N] --serve

Ops run in order, separated by a lone `,`:

    goto X Y [--ms T]            pointer to a global logical position (Y down)
    goto-canvas X Y [--ms T]     pointer to a canvas point (Y up)
    goto-window ID [FX FY] [--ms T]
                                 pointer to a point inside a window; FX FY are
                                 fractions of its size from its top-left. Where
                                 `msg cursor` has no canvas point (an older
                                 build, the lock screen) both need one output
    move DX DY [--steps N] [--ms T]   raw relative motion, open loop
    down B | up B | click B      B: left right middle back forward
    key-down K | key-up K | key K    K: leftalt leftctrl leftmeta leftshift a ...
    scroll N                     wheel clicks, positive scrolls down
    touch-tap N X Y [--output NAME] [--ms T]
                                 N fingers tap around a position on an output
                                 (the first one by default), in its logical
                                 pixels, held T ms (default 60); each output
                                 gets its own touchscreen, driftwm-rig-touch-NAME
    touch-down F X Y [--output NAME]
                                 finger F (a short name: a, b, ...) touches a
                                 position on an output, as touch-tap does, and
                                 stays down until touch-up or release
    touch-move F X Y [--ms T]    finger F slides in a straight line to X Y on
                                 its own touchscreen over T ms (default 300)
    touch-up F                   finger F lifts
    touch-drag X1 Y1 X2 Y2 [--output NAME] [--ms T] [--hold H]
                                 one finger touches X1 Y1, rests H ms (default
                                 150) so the press is not a flick, slides to
                                 X2 Y2 over T ms (default 400), rests 100 ms
                                 and lifts
    pad-scroll DX DY [--ms T] [--flick]
                                 two fingers on the touchpad move DX DY mm
                                 (Y down) over T ms (default 400); without
                                 --flick they slow to a stop and rest before
                                 lifting, with it they lift at full speed
    pad-swipe N DX DY [--ms T]   N fingers (3 to 5) move DX DY mm
    pad-pinch N SCALE [--ms T]   N fingers (2 to 5) spread to SCALE times their
                                 distance (below 1 pinches in)
    pad-wave swipe|pinch N AMPLITUDE PERIOD_MS --seconds S
                                 N fingers land once, follow a sine of
                                 PERIOD_MS for S seconds and on to where they
                                 stand still, rest and lift: a swipe (3 to 5)
                                 sways AMPLITUDE mm either way in x, a pinch
                                 (2 to 5) goes from its spread in to
                                 1 - AMPLITUDE times it and back; PERIOD_MS
                                 and S set its timing, so it ignores --ms,
                                 --steps, --hold and every other option
    pad-hold N S                 N fingers rest on the touchpad S seconds
    release                      let go of every key, button and finger held
    sleep S
    cursor                       print the compositor's cursor reply

Each touchscreen is a device of its own, and a finger takes the lowest slot
free on its device, so the first finger on each of two outputs is slot 0 of
its own device, as on real panels.

Each op prints one line: CLOCK_MONOTONIC in ms, the op, its result. A `goto`
that stalls aborts the rest of the list, since what follows would land
somewhere else. Everything held is released and the devices are destroyed on
any exit.

--serve keeps one set of devices and reads one op list per line from stdin,
answering each with one JSON line: {"ok": true, "lines": [...]} or
{"ok": false, "error": "...", "lines": [...]}. Keys, buttons and touch-down
fingers stay held from one line to the next until `release`; a failed list
releases them. --max-seconds then bounds each list. The devices go once
stdin has closed and every list read has run, so lists piped in run to
their end. A pad-wave, which runs for seconds, does not wait: on a closed
stdin it stops between two frames, says so on stderr, lets go of
everything and exits 1.
"""

import fcntl
import glob
import json
import math
import os
import select
import shlex
import signal
import socket
import struct
import subprocess
import sys
import time

RIG_PRODUCT = "driftwm-rig"

EV_SYN, EV_KEY, EV_REL = 0, 1, 2
REL_X, REL_Y, REL_HWHEEL, REL_WHEEL = 0, 1, 6, 8
REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES = 0x0B, 0x0C
BUS_VIRTUAL = 0x06
EV_ABS = 3
ABS_X, ABS_Y = 0, 1
ABS_MT_SLOT, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_TRACKING_ID = 0x2F, 0x35, 0x36, 0x39
BTN_LEFT, BTN_TOUCH = 0x110, 0x14A
BTN_TOOL_FINGER, BTN_TOOL_QUINTTAP = 0x145, 0x148
BTN_TOOL_DOUBLETAP, BTN_TOOL_TRIPLETAP, BTN_TOOL_QUADTAP = 0x14D, 0x14E, 0x14F
INPUT_PROP_POINTER, INPUT_PROP_DIRECT, INPUT_PROP_BUTTONPAD = 0, 1, 2
BUS_USB = 0x03

TOUCH_NAME = "driftwm-rig-touch"
# Touch coordinates are sent in tenths of a logical pixel.
TOUCH_UNITS = 10
TOUCH_SLOTS = 10
TOUCH_FRAME = 0.010

PAD_NAME = "driftwm-rig-touchpad"
PAD_MM = (100, 70)
PAD_RES = 40
PAD_SLOTS = 5
PAD_CENTRE = (50.0, 35.0)
PAD_TOOLS = {1: BTN_TOOL_FINGER, 2: BTN_TOOL_DOUBLETAP, 3: BTN_TOOL_TRIPLETAP,
             4: BTN_TOOL_QUADTAP, 5: BTN_TOOL_QUINTTAP}
# A real touchpad reports every 8-12 ms.
PAD_FRAME = 0.010
# Momentum takes its speed from the last 80 ms of motion and launches when
# the fingers lift or rest 50 ms. A stroke that is not a flick therefore
# slows to zero over its last 150 ms and rests before the lift.
EASE_SECONDS = 0.15
REST_SECONDS = 0.12

BUTTONS = {"left": 0x110, "right": 0x111, "middle": 0x112, "back": 0x113, "forward": 0x114}

KEYS = {
    "esc": 1, "minus": 12, "equal": 13, "backspace": 14, "tab": 15, "enter": 28,
    "dot": 52, "capslock": 58,
    "leftctrl": 29, "leftshift": 42, "rightshift": 54, "leftalt": 56, "space": 57,
    "f11": 87, "f12": 88, "rightctrl": 97, "rightalt": 100, "home": 102, "up": 103,
    "pageup": 104, "left": 105, "right": 106, "end": 107, "down": 108,
    "pagedown": 109, "delete": 111, "leftmeta": 125, "rightmeta": 126,
}
KEYS.update({c: 2 + i for i, c in enumerate("1234567890")})
KEYS.update({c: 16 + i for i, c in enumerate("qwertyuiop")})
KEYS.update({c: 30 + i for i, c in enumerate("asdfghjkl")})
KEYS.update({c: 44 + i for i, c in enumerate("zxcvbnm")})
KEYS.update({f"f{i}": 58 + i for i in range(1, 11)})


def _iow(nr, size):
    return (1 << 30) | (size << 16) | (ord("U") << 8) | nr


UI_DEV_CREATE = (ord("U") << 8) | 1
UI_DEV_DESTROY = (ord("U") << 8) | 2
SETUP_FMT = "HHHH80sI"
EVENT_FMT = "qqHHi"
assert struct.calcsize(SETUP_FMT) == 92 and struct.calcsize(EVENT_FMT) == 24
UI_DEV_SETUP = _iow(3, 92)
UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_RELBIT = _iow(100, 4), _iow(101, 4), _iow(102, 4)
UI_SET_ABSBIT, UI_SET_PROPBIT = _iow(103, 4), _iow(110, 4)
ABS_SETUP_FMT = "H2x6i"
assert struct.calcsize(ABS_SETUP_FMT) == 28
UI_ABS_SETUP = _iow(4, 28)


class OpError(ValueError):
    """A malformed op list: reported before anything runs."""


class ListTimeout(Exception):
    pass


class HostGone(Exception):
    """--serve's stdin closed while a pad-wave ran: nobody waits for its answer."""


class Host:
    """--serve's stdin, read without Python's buffer, so a check between two
    of a wave's frames sees a closed pipe as soon as it closes."""

    def __init__(self):
        self.pending = b""
        self.closed = False

    def gone(self):
        if not self.closed and select.select([0], [], [], 0)[0]:
            data = os.read(0, 65536)
            self.pending += data
            self.closed = not data
        return self.closed

    def lines(self):
        while True:
            if b"\n" in self.pending:
                line, self.pending = self.pending.split(b"\n", 1)
                yield line.decode()
            elif self.closed:
                if self.pending:
                    yield self.pending.decode()
                return
            else:
                data = os.read(0, 65536)
                self.pending += data
                self.closed = not data


def in_rig_guest():
    """The rig boots its VM with this DMI product name; no override exists,
    because a marker file or a variable could be faked where it matters."""
    try:
        with open("/sys/class/dmi/id/product_name") as f:
            product = f.read().strip()
        with open("/proc/cpuinfo") as f:
            virtual = any(line.startswith("flags") and "hypervisor" in line.split() for line in f)
    except OSError:
        return False
    return product == RIG_PRODUCT and virtual


class Device:
    def __init__(self, name, keys, rels, dry, abs_axes=None, props=(), product=0x5D0F,
                 bus=BUS_VIRTUAL):
        """`abs_axes` maps an axis code to (minimum, maximum, units per mm)."""
        self.name, self.dry, self.fd = name, dry, None
        if dry:
            return
        if not in_rig_guest():
            sys.exit(f"input.py: refusing to create {name}: this is not the rig VM "
                     f"(DMI product {RIG_PRODUCT!r} and a hypervisor CPU flag)")
        try:
            self.fd = os.open("/dev/uinput", os.O_WRONLY)
        except OSError as e:
            sys.exit(f"cannot open /dev/uinput ({e.strerror})")
        fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_KEY)
        for k in keys:
            fcntl.ioctl(self.fd, UI_SET_KEYBIT, k)
        if rels:
            fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_REL)
            for r in rels:
                fcntl.ioctl(self.fd, UI_SET_RELBIT, r)
        for prop in props:
            fcntl.ioctl(self.fd, UI_SET_PROPBIT, prop)
        if abs_axes:
            fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_ABS)
            for code in abs_axes:
                fcntl.ioctl(self.fd, UI_SET_ABSBIT, code)
        setup = struct.pack(SETUP_FMT, bus, 0x1209, product, 1, name.encode(), 0)
        fcntl.ioctl(self.fd, UI_DEV_SETUP, setup)
        for code, (lo, hi, res) in (abs_axes or {}).items():
            fcntl.ioctl(self.fd, UI_ABS_SETUP,
                        struct.pack(ABS_SETUP_FMT, code, 0, lo, hi, 0, 0, res))
        fcntl.ioctl(self.fd, UI_DEV_CREATE)

    def emit(self, *events):
        """Write events as one frame, closed by SYN_REPORT."""
        if self.dry:
            print(f"    {self.name}: {list(events)}", file=sys.stderr)
            return
        frame = b"".join(struct.pack(EVENT_FMT, 0, 0, t, c, v) for t, c, v in events)
        os.write(self.fd, frame + struct.pack(EVENT_FMT, 0, 0, EV_SYN, 0, 0))

    def destroy(self):
        if self.fd is not None:
            fcntl.ioctl(self.fd, UI_DEV_DESTROY)
            os.close(self.fd)
            self.fd = None


def live_ipc_socket():
    """The IPC socket a running compositor answers on: after a session
    restart the one this process started with may be gone."""
    runtime = os.environ.get("XDG_RUNTIME_DIR", "")
    for path in sorted(glob.glob(os.path.join(runtime, "driftwm", "ipc-*.sock"))):
        probe = socket.socket(socket.AF_UNIX)
        try:
            probe.connect(path)
            return path
        except OSError:
            continue
        finally:
            probe.close()
    return None


def msg(*args):
    for attempt in range(2):
        out = subprocess.run(["driftwm", "msg", *args, "--json"],
                             capture_output=True, text=True, timeout=5)
        if out.returncode == 0:
            return json.loads(out.stdout)["Ok"]
        if attempt == 0 and (path := live_ipc_socket()):
            os.environ["DRIFTWM_SOCKET"] = path
            continue
        raise RuntimeError(f"driftwm msg {' '.join(args)}: {(out.stderr or out.stdout).strip()}")


def canvas_error(x, y, state):
    """Screen pixels from the pointer to the canvas point (x, y), Y up."""
    c = msg("cursor")["Cursor"]
    if "canvas" in c:
        return (x - c["canvas"]["x"]) * state["zoom"], -(y - c["canvas"]["y"]) * state["zoom"]
    # No canvas point (an older build, or the lock screen): place (x, y) on
    # the pointer's output by its camera, the canvas point at its centre. The
    # state carries no output positions, so that output must be the layout.
    if len(state["outputs"]) > 1:
        raise RuntimeError("msg cursor has no canvas point, which more than one output needs")
    o = next(o for o in state["outputs"] if o["name"] == c["output"])
    (cx, cy), zoom, (w, h) = o["camera"], o["zoom"], o["size"]
    return w / 2 + (x - cx) * zoom - c["x"], h / 2 - (y - cy) * zoom - c["y"]


class Driver:
    def __init__(self, dry, settle):
        self.dry = dry
        self.settle = settle
        self.touchscreens = {}
        self.fingers = {}
        self.named_fingers = {}
        self.pad = None
        self.pad_fingers = 0
        self.next_tracking_id = 1
        self.host = None
        self.mouse = Device("driftwm-rig-mouse", BUTTONS.values(),
                            [REL_X, REL_Y, REL_HWHEEL, REL_WHEEL,
                             REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES], dry)
        self.kbd = Device("driftwm-rig-keyboard", KEYS.values(), [], dry, product=0x5D10)
        self.held = set()
        self.wait_for_devices()

    def wait_for_devices(self):
        # udev, libinput and the compositor all have to see a new device
        # before its first event means anything.
        if not self.dry:
            time.sleep(self.settle)

    def sleep(self, seconds):
        if not self.dry:
            time.sleep(seconds)

    def touchscreen(self, output):
        """The touchscreen for `output` (the first output when None). driftwm
        maps each touchscreen to one output, by its name in the config, so
        every output gets a device of its own."""
        outputs = [] if self.dry else msg("state")["State"]["outputs"]
        if output is None:
            output = outputs[0]["name"] if outputs else "Virtual-1"
        if output not in self.touchscreens:
            size = (1920, 1080) if self.dry else next(
                (o["size"] for o in outputs if o["name"] == output), None)
            if size is None:
                raise RuntimeError(f"no output named {output}")
            w, h = size
            # libinput spreads the device's range over the whole output, so
            # the range is the output's logical size.
            device = Device(
                f"{TOUCH_NAME}-{output}", [BTN_TOUCH], [], self.dry, props=[INPUT_PROP_DIRECT],
                product=0x5D20 + len(self.touchscreens),
                abs_axes={
                    ABS_X: (0, w * TOUCH_UNITS - 1, 57),
                    ABS_Y: (0, h * TOUCH_UNITS - 1, 57),
                    ABS_MT_POSITION_X: (0, w * TOUCH_UNITS - 1, 57),
                    ABS_MT_POSITION_Y: (0, h * TOUCH_UNITS - 1, 57),
                    ABS_MT_SLOT: (0, TOUCH_SLOTS - 1, 0),
                    ABS_MT_TRACKING_ID: (0, 65535, 0),
                })
            self.touchscreens[output] = (device, (w, h))
            self.wait_for_devices()
        return self.touchscreens[output]

    def touchpad(self):
        if self.pad is None:
            xmax, ymax = PAD_MM[0] * PAD_RES - 1, PAD_MM[1] * PAD_RES - 1
            # A clickpad libinput takes for a real one: pointer and buttonpad
            # properties, slots, and the finger-count tools. No pressure or
            # contact size, so palm and thumb detection stay out of the way.
            self.pad = Device(
                PAD_NAME, [BTN_LEFT, BTN_TOUCH, *PAD_TOOLS.values()], [], self.dry,
                props=[INPUT_PROP_POINTER, INPUT_PROP_BUTTONPAD], product=0x5D30, bus=BUS_USB,
                abs_axes={
                    ABS_X: (0, xmax, PAD_RES),
                    ABS_Y: (0, ymax, PAD_RES),
                    ABS_MT_SLOT: (0, PAD_SLOTS - 1, 0),
                    ABS_MT_TRACKING_ID: (0, 65535, 0),
                    ABS_MT_POSITION_X: (0, xmax, PAD_RES),
                    ABS_MT_POSITION_Y: (0, ymax, PAD_RES),
                })
            self.wait_for_devices()
        return self.pad

    def press(self, dev, code, down):
        dev.emit((EV_KEY, code, 1 if down else 0))
        (self.held.add if down else self.held.discard)((dev, code))

    def rel(self, dx, dy):
        events = [(EV_REL, a, v) for a, v in ((REL_X, dx), (REL_Y, dy)) if v]
        if events:
            self.mouse.emit(*events)

    def touch_press(self, device, x, y):
        """Put a finger down on the device's lowest free slot; returns it."""
        down = self.fingers.setdefault(device, {})
        slot = next((s for s in range(TOUCH_SLOTS) if s not in down), None)
        if slot is None:
            raise RuntimeError(f"all {TOUCH_SLOTS} slots of {device.name} are down")
        ux, uy = int(x * TOUCH_UNITS), int(y * TOUCH_UNITS)
        events = [(EV_ABS, ABS_MT_SLOT, slot),
                  (EV_ABS, ABS_MT_TRACKING_ID, self.next_tracking_id),
                  (EV_ABS, ABS_MT_POSITION_X, ux), (EV_ABS, ABS_MT_POSITION_Y, uy)]
        if not down:
            events += [(EV_KEY, BTN_TOUCH, 1), (EV_ABS, ABS_X, ux), (EV_ABS, ABS_Y, uy)]
        self.next_tracking_id += 1
        device.emit(*events)
        down[slot] = (x, y)
        return slot

    def touch_slide(self, device, slot, x, y, ms):
        """Slide a finger straight to (x, y), one frame every TOUCH_FRAME
        seconds on a fixed schedule, the last one exactly there."""
        down = self.fingers[device]
        x0, y0 = down[slot]
        n = max(1, round(ms / 1000 / TOUCH_FRAME))
        points = [(x0 + (x - x0) * i / n, y0 + (y - y0) * i / n) for i in range(1, n)]
        due = time.monotonic()
        for px, py in [*points, (x, y)]:
            due += TOUCH_FRAME
            if not self.dry:
                time.sleep(max(0.0, due - time.monotonic()))
            ux, uy = int(px * TOUCH_UNITS), int(py * TOUCH_UNITS)
            events = [(EV_ABS, ABS_MT_SLOT, slot),
                      (EV_ABS, ABS_MT_POSITION_X, ux), (EV_ABS, ABS_MT_POSITION_Y, uy)]
            # The single-touch axes follow one finger, as a panel's do.
            if slot == min(down):
                events += [(EV_ABS, ABS_X, ux), (EV_ABS, ABS_Y, uy)]
            device.emit(*events)
            down[slot] = (px, py)

    def touch_lift(self, device, slot):
        down = self.fingers[device]
        del down[slot]
        events = [(EV_ABS, ABS_MT_SLOT, slot), (EV_ABS, ABS_MT_TRACKING_ID, -1)]
        if not down:
            events.append((EV_KEY, BTN_TOUCH, 0))
        device.emit(*events)

    def touch_tap(self, n, x, y, ms, output):
        device, size = self.touchscreen(output)
        points = [(x + (i - (n - 1) / 2) * 40, y) for i in range(n)]
        check_on_output(points, size)
        slots = []
        for px, py in points:
            slots.append(self.touch_press(device, px, py))
            self.sleep(0.008)
        self.sleep(ms / 1000)
        for slot in slots:
            self.touch_lift(device, slot)
            self.sleep(0.008)
        return "ok"

    def touch_down(self, name, x, y, output):
        if name in self.named_fingers:
            raise RuntimeError(f"finger {name} is already down")
        device, size = self.touchscreen(output)
        check_on_output([(x, y)], size)
        slot = self.touch_press(device, x, y)
        self.named_fingers[name] = (device, size, slot)
        return f"ok slot={slot}"

    def named_finger(self, name):
        if name not in self.named_fingers:
            raise RuntimeError(f"no finger {name} is down")
        return self.named_fingers[name]

    def touch_move(self, name, x, y, ms):
        device, size, slot = self.named_finger(name)
        check_on_output([(x, y)], size)
        self.touch_slide(device, slot, x, y, ms)
        return "ok"

    def touch_up(self, name):
        device, _, slot = self.named_finger(name)
        del self.named_fingers[name]
        self.touch_lift(device, slot)
        return "ok"

    def touch_drag(self, x1, y1, x2, y2, ms, hold, output):
        device, size = self.touchscreen(output)
        check_on_output([(x1, y1), (x2, y2)], size)
        slot = self.touch_press(device, x1, y1)
        self.sleep(hold / 1000)
        self.touch_slide(device, slot, x2, y2, ms)
        self.sleep(0.1)
        self.touch_lift(device, slot)
        return "ok"

    def lift_fingers(self):
        for device, down in self.fingers.items():
            for slot in sorted(down):
                try:
                    self.touch_lift(device, slot)
                except OSError:
                    pass
                self.sleep(0.008)
        self.named_fingers.clear()
        if self.pad_fingers:
            self.pad_lift()

    def pad_frame(self, points, first=False):
        events = []
        for slot, (x, y) in enumerate(points):
            events.append((EV_ABS, ABS_MT_SLOT, slot))
            if first:
                events.append((EV_ABS, ABS_MT_TRACKING_ID, self.next_tracking_id))
                self.next_tracking_id += 1
            events += [(EV_ABS, ABS_MT_POSITION_X, round(x * PAD_RES)),
                       (EV_ABS, ABS_MT_POSITION_Y, round(y * PAD_RES))]
        x0, y0 = points[0]
        events += [(EV_ABS, ABS_X, round(x0 * PAD_RES)), (EV_ABS, ABS_Y, round(y0 * PAD_RES))]
        if first:
            events += [(EV_KEY, BTN_TOUCH, 1), (EV_KEY, PAD_TOOLS[len(points)], 1)]
            self.pad_fingers = len(points)
        self.pad.emit(*events)

    def pad_lift(self):
        events = []
        for slot in range(self.pad_fingers):
            events += [(EV_ABS, ABS_MT_SLOT, slot), (EV_ABS, ABS_MT_TRACKING_ID, -1)]
        events += [(EV_KEY, BTN_TOUCH, 0), (EV_KEY, PAD_TOOLS[self.pad_fingers], 0)]
        try:
            self.pad.emit(*events)
        except OSError:
            pass
        self.pad_fingers = 0

    def pad_gesture(self, frames, rest, watch_host=False):
        """Land the fingers on the first of `frames`, move through the rest
        one frame every PAD_FRAME seconds on a fixed schedule, hold still
        `rest` seconds, and lift. With `watch_host`, a closed --serve stdin
        stops it between two frames."""
        self.touchpad()
        frames = iter(frames)
        self.pad_frame(next(frames), first=True)
        count = 1
        due = time.monotonic()
        for points in frames:
            due += PAD_FRAME
            if not self.dry:
                time.sleep(max(0.0, due - time.monotonic()))
            # A wave lasts the whole run: one whose load has gone must not
            # go on moving the canvas.
            if watch_host and self.host and self.host.gone():
                raise HostGone(f"the host side closed stdin, so the wave stopped after {count} frames")
            self.pad_frame(points)
            count += 1
        self.sleep(rest)
        self.pad_lift()
        return f"ok frames={count}"

    def release_all(self):
        self.lift_fingers()
        for dev, code in list(self.held):
            try:
                dev.emit((EV_KEY, code, 0))
            except OSError:
                pass
        self.held.clear()

    def close(self):
        self.release_all()
        self.sleep(0.05)
        for dev in (self.mouse, self.kbd, self.pad, *(d for d, _ in self.touchscreens.values())):
            if dev:
                dev.destroy()

    def travel(self, dx, dy, steps, ms):
        """Send dx,dy counts as `steps` small frames spread over `ms`."""
        steps = max(1, steps)
        sent_x = sent_y = 0
        for i in range(1, steps + 1):
            tx, ty = round(dx * i / steps), round(dy * i / steps)
            self.rel(tx - sent_x, ty - sent_y)
            sent_x, sent_y = tx, ty
            if not self.dry:
                time.sleep(ms / 1000 / steps)

    def seek(self, error, ms):
        """Closed loop: `error()` gives the remaining (x, y) in screen pixels."""
        if self.dry:
            return "dry-run"
        gain, stalls, best = 1.0, 0, None
        for it in range(1, 81):
            ex, ey = error()
            dist = math.hypot(ex, ey)
            if dist <= 1.0:
                return f"ok iters={it} residual={dist:.2f}"
            if best is not None and dist > best - 0.2:
                stalls += 1
                if stalls >= 4:
                    # The target is off-screen or behind an edge. Whatever
                    # follows (a press, a key) would land somewhere else.
                    raise RuntimeError(
                        f"pointer stalled short of the target, residual=({ex:.1f},{ey:.1f})")
            else:
                stalls = 0
            best = dist if best is None else min(best, dist)
            cx, cy = ex / gain, ey / gain
            counts = math.hypot(cx, cy)
            if counts > 300:
                cx, cy = cx * 300 / counts, cy * 300 / counts
                counts = 300
            # The first leg of a timed move carries the whole trip slowly;
            # corrections after it stay quick.
            leg_ms = ms if (ms and it == 1) else max(8, counts * 0.6)
            if ms and it == 1:
                cx, cy = ex / gain, ey / gain
                counts = math.hypot(cx, cy)
            self.travel(cx, cy, max(1, int(counts / 6)), leg_ms)
            time.sleep(0.035)
            nx, ny = error()
            moved = dist - math.hypot(nx, ny)
            if counts >= 4 and moved > 0.5:
                gain = min(6.0, max(0.15, 0.5 * gain + 0.5 * moved / counts))
        ex, ey = error()
        raise RuntimeError(f"pointer did not converge, residual=({ex:.1f},{ey:.1f})")


def progress(seconds, flick):
    """Fraction of the stroke done at each frame: constant speed to the
    end for a flick, otherwise easing to zero speed over EASE_SECONDS."""
    n = max(2, round(seconds / PAD_FRAME))
    total = n * PAD_FRAME
    if flick:
        return [i / n for i in range(n + 1)]
    ease = min(EASE_SECONDS, total / 2)
    speed = 1 / (total - ease / 2)
    out = []
    for i in range(n + 1):
        t = i * PAD_FRAME
        if t <= total - ease:
            out.append(speed * t)
        else:
            u = t - (total - ease)
            out.append(min(1.0, speed * (total - ease) + speed * (u - u * u / (2 * ease))))
    return out


def finger_row(n):
    """Offsets of n fingers side by side, 18-20 mm apart like a hand's."""
    spacing = 20 if n == 2 else 18
    return [((i - (n - 1) / 2) * spacing, 0.0) for i in range(n)]


def slide_frames(n, dx, dy, seconds, flick):
    cx, cy = PAD_CENTRE
    return [[(cx + ox + dx * p, cy + oy + dy * p) for ox, oy in finger_row(n)]
            for p in progress(seconds, flick)]


def finger_circle(n, scale):
    """n fingers around the pad's centre, at `scale` times their spread."""
    cx, cy = PAD_CENTRE
    # libinput tells a pinch of three from a swipe by the top-most and the
    # bottom-most touch alone, which must start off in opposite directions.
    # On a circle both drift the same way along x and read as a swipe; in a
    # row they tie and it cancels. A thumb straight under a finger moves
    # along y only.
    if n == 3:
        return [(cx, cy - 15 * scale), (cx + 18 * scale, cy - 10 * scale), (cx, cy + 15 * scale)]
    radius = (12 if n == 2 else 15) * scale
    return [(cx + radius * math.cos(2 * math.pi * i / n), cy + radius * math.sin(2 * math.pi * i / n))
            for i in range(n)]


def pinch_frames(n, scale, seconds):
    return [finger_circle(n, 1 + (scale - 1) * p) for p in progress(seconds, False)]


def wave(kind, n, amplitude, period):
    """The fingers' points t seconds into a wave of `period` seconds; the
    times in its first period at which they reach farthest either way; and
    those at which it may end, standing still, since a lift at speed would
    fling the canvas. A swipe starts mid-sway, as a start at a turn would
    land near the pad's edge, and ends at either turn; a pinch starts at
    its full spread and ends there."""
    if kind == "swipe":
        cx, cy = PAD_CENTRE
        row = finger_row(n)

        def at(t):
            dx = amplitude * math.sin(2 * math.pi * t / period)
            return [(cx + ox + dx, cy + oy) for ox, oy in row]
        turns = (period / 4, 3 * period / 4)
        return at, turns, turns

    def at(t):
        return finger_circle(n, 1 - amplitude * (1 - math.cos(2 * math.pi * t / period)) / 2)
    return at, (0, period / 2), (0,)


def wave_frames(at, ends, period, seconds):
    """One frame per PAD_FRAME, made as it is sent, from the landing to the
    first of the `ends` (repeating every period) at or after `seconds`."""
    end = min(t + period * math.ceil(max(0.0, seconds - t) / period) for t in ends)
    return (at(i * PAD_FRAME) for i in range(round(end / PAD_FRAME) + 1))


def check_on_output(points, size):
    w, h = size
    if any(not (0 <= px < w and 0 <= py < h) for px, py in points):
        raise RuntimeError(f"touch points fall off the {w}x{h} output: {points}")


def check_on_pad(name, frames):
    w, h = PAD_MM
    for points in frames:
        for x, y in points:
            if not (1 <= x <= w - 1 and 1 <= y <= h - 1):
                raise OpError(f"{name}: a finger leaves the {w}x{h} mm pad at ({x:.0f}, {y:.0f})")
    return frames


def parse(argv):
    """Validate the whole op list and return closures, before any op runs."""
    groups, cur = [], []
    for a in argv:
        if a == ",":
            groups.append(cur)
            cur = []
        else:
            cur.append(a)
    groups.append(cur)
    ops = []
    for g in groups:
        if not g:
            raise OpError("empty op")
        name, args, flags = g[0], [], {}
        rest = g[1:]
        while rest:
            if rest[0] in ("--ms", "--steps", "--output", "--hold", "--seconds"):
                if len(rest) < 2:
                    raise OpError(f"{name}: {rest[0]} needs a value")
                try:
                    flags[rest[0][2:]] = rest[1] if rest[0] == "--output" else float(rest[1])
                except ValueError:
                    raise OpError(f"{name}: {rest[0]} is not a number: {rest[1]}") from None
                rest = rest[2:]
            elif rest[0] == "--flick":
                flags["flick"] = True
                rest = rest[1:]
            else:
                args.append(rest[0])
                rest = rest[1:]
        ops.append((name, args, flags, build(name, args, flags)))
    return ops


def build(name, args, flags):
    def need(n, *alts):
        if len(args) not in (n, *alts):
            raise OpError(f"{name}: wrong number of arguments: {args}")

    def num(s):
        try:
            return float(s)
        except ValueError:
            raise OpError(f"{name}: not a number: {s}") from None

    def finger(s):
        # A word, so a forgotten name cannot shift a coordinate into its place.
        if not s.isidentifier():
            raise OpError(f"{name}: a finger is a short name like a or b, not {s}")
        return s

    if "seconds" in flags and name != "pad-wave":
        raise OpError(f"{name}: takes no --seconds, which is pad-wave's alone")
    ms = flags.get("ms")
    if name == "goto":
        need(2)
        x, y = num(args[0]), num(args[1])

        def err():
            c = msg("cursor")["Cursor"]
            return x - c["x"], y - c["y"]
        return lambda d: d.seek(err, ms)
    if name == "goto-canvas":
        need(2)
        x, y = num(args[0]), num(args[1])
        return lambda d: d.seek(lambda: canvas_error(x, y, msg("state")["State"]), ms)
    if name == "goto-window":
        need(1, 3)
        wid = int(num(args[0]))
        fx, fy = (num(args[1]), num(args[2])) if len(args) == 3 else (0.5, 0.5)

        def err():
            s = msg("state")["State"]
            w = next((w for w in s["windows"] if w["id"] == wid), None)
            if w is None:
                raise RuntimeError(f"no window with id {wid}")
            tx = w["position"][0] + (fx - 0.5) * w["size"][0]
            ty = w["position"][1] - (fy - 0.5) * w["size"][1]
            return canvas_error(tx, ty, s)
        return lambda d: d.seek(err, ms)
    if name == "move":
        need(2)
        dx, dy = num(args[0]), num(args[1])
        steps = int(flags.get("steps", max(1, math.hypot(dx, dy) / 6)))
        return lambda d: d.travel(dx, dy, steps, ms or steps * 4) or "ok"
    if name in ("down", "up", "click"):
        need(1)
        if args[0] not in BUTTONS:
            raise OpError(f"{name}: unknown button {args[0]}")
        code = BUTTONS[args[0]]
        return lambda d: press_op(d, d.mouse, code, name)
    if name in ("key-down", "key-up", "key"):
        need(1)
        if args[0] not in KEYS:
            raise OpError(f"{name}: unknown key {args[0]}")
        code = KEYS[args[0]]
        return lambda d: press_op(d, d.kbd, code, name.replace("key-", "").replace("key", "click"))
    if name == "scroll":
        need(1)
        n = int(num(args[0]))

        def scroll(d):
            step = 1 if n > 0 else -1
            for _ in range(abs(n)):
                d.mouse.emit((EV_REL, REL_WHEEL, -step), (EV_REL, REL_WHEEL_HI_RES, -120 * step))
                if not d.dry:
                    time.sleep(0.03)
            return "ok"
        return scroll
    if name == "touch-tap":
        need(3)
        n, x, y = int(num(args[0])), num(args[1]), num(args[2])
        if not 1 <= n <= 5:
            raise OpError(f"{name}: 1 to 5 fingers, not {n}")
        output = flags.get("output")
        return lambda d: d.touch_tap(n, x, y, ms or 60, output)
    if name == "touch-down":
        need(3)
        f, x, y = finger(args[0]), num(args[1]), num(args[2])
        output = flags.get("output")
        return lambda d: d.touch_down(f, x, y, output)
    if name == "touch-move":
        need(3)
        f, x, y = finger(args[0]), num(args[1]), num(args[2])
        return lambda d: d.touch_move(f, x, y, ms or 300)
    if name == "touch-up":
        need(1)
        f = finger(args[0])
        return lambda d: d.touch_up(f)
    if name == "touch-drag":
        need(4)
        x1, y1, x2, y2 = map(num, args)
        output, hold = flags.get("output"), flags.get("hold", 150)
        return lambda d: d.touch_drag(x1, y1, x2, y2, ms or 400, hold, output)
    seconds = (ms or 400) / 1000
    if name == "pad-scroll":
        need(2)
        flick = flags.get("flick", False)
        frames = check_on_pad(name, slide_frames(2, num(args[0]), num(args[1]), seconds, flick))
        return lambda d: d.pad_gesture(frames, 0 if flick else REST_SECONDS)
    if name == "pad-swipe":
        need(3)
        n = int(num(args[0]))
        if not 3 <= n <= 5:
            raise OpError(f"{name}: 3 to 5 fingers, not {n}")
        frames = check_on_pad(name, slide_frames(n, num(args[1]), num(args[2]), seconds, False))
        return lambda d: d.pad_gesture(frames, REST_SECONDS)
    if name == "pad-pinch":
        need(2)
        n, scale = int(num(args[0])), num(args[1])
        if not 2 <= n <= 5:
            raise OpError(f"{name}: 2 to 5 fingers, not {n}")
        frames = check_on_pad(name, pinch_frames(n, scale, seconds))
        return lambda d: d.pad_gesture(frames, REST_SECONDS)
    if name == "pad-wave":
        need(4)
        kind, n, amplitude, period = args[0], int(num(args[1])), num(args[2]), num(args[3]) / 1000
        low = {"swipe": 3, "pinch": 2}.get(kind)
        if low is None:
            raise OpError(f"{name}: swipe or pinch, not {kind}")
        if not low <= n <= 5:
            raise OpError(f"{name}: {low} to 5 fingers for a {kind}, not {n}")
        if not (0 < amplitude < 1 if kind == "pinch" else amplitude > 0):
            raise OpError(f"{name}: AMPLITUDE is {'between 0 and 1' if kind == 'pinch' else 'above 0'}"
                          f" for a {kind}, not {args[2]}")
        if period < 0.1:
            raise OpError(f"{name}: PERIOD_MS is 100 or more, not {args[3]}")
        length = flags.get("seconds", 0)
        # float() takes inf, which no wave can end, and nan, which ends one
        # at its first turn.
        if not (math.isfinite(length) and length > 0):
            raise OpError(f"{name}: --seconds S, with S a finite number above 0")
        at, extremes, ends = wave(kind, n, amplitude, period)
        check_on_pad(name, [at(t) for t in extremes])
        return lambda d: d.pad_gesture(wave_frames(at, ends, period, length), REST_SECONDS,
                                       watch_host=True)
    if name == "pad-hold":
        need(2)
        n, hold = int(num(args[0])), num(args[1])
        if not 1 <= n <= 5:
            raise OpError(f"{name}: 1 to 5 fingers, not {n}")
        frames = [[(PAD_CENTRE[0] + ox, PAD_CENTRE[1] + oy) for ox, oy in finger_row(n)]]
        return lambda d: d.pad_gesture(frames, hold)
    if name == "release":
        need(0)
        return lambda d: d.release_all() or "ok"
    if name == "sleep":
        need(1)
        s = num(args[0])
        return lambda d: (None if d.dry else time.sleep(s)) or "ok"
    if name == "cursor":
        need(0)
        return lambda d: "dry-run" if d.dry else json.dumps(msg("cursor")["Cursor"])
    raise OpError(f"unknown op: {name}")


def press_op(d, dev, code, kind):
    if kind in ("down", "click"):
        d.press(dev, code, True)
    if kind == "click" and not d.dry:
        time.sleep(0.04)
    if kind in ("up", "click"):
        d.press(dev, code, False)
    return "ok"


ABORTS = (RuntimeError, ListTimeout, subprocess.SubprocessError, KeyError, ValueError,
          StopIteration, OSError)


def run_list(d, ops, max_seconds, report):
    signal.alarm(int(max_seconds))
    try:
        for name, args, _flags, run in ops:
            result = run(d)
            report(f"{time.monotonic() * 1000:.0f} {name} {' '.join(args)} -> {result}")
    finally:
        signal.alarm(0)


def serve(d, max_seconds):
    d.host = Host()
    for line in d.host.lines():
        if not line.strip():
            continue
        lines = []
        try:
            run_list(d, parse(shlex.split(line)), max_seconds, lines.append)
            reply = {"ok": True, "lines": lines}
        except ABORTS as e:
            d.release_all()
            reply = {"ok": False, "error": f"{type(e).__name__}: {e}", "lines": lines}
        print(json.dumps(reply), flush=True)


def main():
    argv = sys.argv[1:]
    opts = {"dry": False, "settle": 1.5, "max": 60, "serve": False}
    while argv and argv[0].startswith("--"):
        o = argv.pop(0)
        if o == "--dry-run":
            opts["dry"] = True
        elif o == "--serve":
            opts["serve"] = True
        elif o in ("--settle", "--max-seconds") and argv:
            opts["settle" if o == "--settle" else "max"] = float(argv.pop(0))
        else:
            sys.exit(f"unknown option: {o}")
    if opts["serve"] == bool(argv):
        sys.exit(__doc__)
    try:
        ops = None if opts["serve"] else parse(argv)
    except OpError as e:
        sys.exit(f"input.py: {e}")

    def timeout(_signum, _frame):
        raise ListTimeout(f"the op list ran past {opts['max']:g} s")

    def bail(signum, _frame):
        raise KeyboardInterrupt(f"signal {signum}")

    signal.signal(signal.SIGALRM, timeout)
    for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(s, bail)

    d = Driver(opts["dry"], opts["settle"])
    status = 0
    try:
        if opts["serve"]:
            print(json.dumps({"ok": True, "lines": ["ready"]}), flush=True)
            serve(d, opts["max"])
        else:
            run_list(d, ops, opts["max"], lambda line: print(line, flush=True))
    except HostGone as e:
        # Its answer has nowhere to go. A host that closed only stdin still
        # reads stderr; one whose connection went takes nothing.
        try:
            print(f"input.py: {e}", file=sys.stderr, flush=True)
        except OSError:
            pass
        status = 1
    except (KeyboardInterrupt, *ABORTS) as e:
        print(f"{time.monotonic() * 1000:.0f} ABORTED {type(e).__name__}: {e}", flush=True)
        status = 1
    finally:
        d.close()
    sys.exit(status)


if __name__ == "__main__":
    main()

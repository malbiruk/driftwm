"""A nested instance (dev/scripts/nested) started inside the rig's session."""

import json
import re
import time

import pytest
from conftest import WaitTimeout
from pixels import near, to_screen

pytestmark = pytest.mark.vm_only("the nested script is the guest's copy of dev/scripts")

NESTED = "NESTED_BIN=/usr/local/bin/driftwm /mnt/scripts/nested"
STATE = '"$XDG_RUNTIME_DIR/driftwm/state"'
# The view the nest parks at, which no step gives the session.
NEST_VIEW = (300, -200, 0.5)
NEST_PID = '"$XDG_RUNTIME_DIR/driftwm-nested/pid"'
# The host's own title bar on a window, in logical px.
TITLE_BAR = 25
# Between a free nest's reply (a few ms) and a held-back one's (~1 s).
SLOWEST_REPLY = 0.4
INNER_LOG = "/tmp/rig-nest-inner.log"
RECORDER_SCRIPT = "/tmp/rig-nest-recorder.py"
RECORDER_LOG = "/tmp/rig-nest-recorder.log"
RECORDER_PID = "/tmp/rig-nest-recorder.pid"
# Where the nest's camera goes: far enough to shift its dot grid by a few
# grid spacings plus a remainder.
NEST_VIEW_MOVED = (-150, 90, 0.5)
LATENCY_SCRIPT = "/tmp/rig-nest-latency.py"
# Runs in the guest: one IPC connection moves the nest's camera so it keeps
# drawing; another times `State` round trips. Prints [[seconds, camera x], ...].
LATENCY_PROBE = """
import json, os, socket, sys, threading, time

runtime = os.environ["XDG_RUNTIME_DIR"]
display = open(f"{runtime}/driftwm-nested/display").read().strip()


def connect():
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(30)
    sock.connect(f"{runtime}/driftwm/ipc-{display}.sock")
    return sock.makefile("rw")


def ask(conn, request):
    conn.write(json.dumps(request) + "\\n")
    conn.flush()
    return json.loads(conn.readline())


mover, timer = connect(), connect()
done = False


def move():
    x = 0
    while not done:
        x = 400 - x
        ask(mover, {"Camera": [x, 0]})
        time.sleep(0.2)


thread = threading.Thread(target=move)
thread.start()
replies = []
end = time.monotonic() + float(sys.argv[1])
while time.monotonic() < end:
    start = time.monotonic()
    camera = ask(timer, "State")["Ok"]["State"]["camera"]
    replies.append((time.monotonic() - start, camera[0]))
    time.sleep(0.02)
done = True
thread.join()
print(json.dumps(replies))
"""


def session_state(rig):
    return rig.sh_bytes(f"cat {STATE} 2>/dev/null || printf '<no state file>'")


def without_window_list(state):
    """A state file's content without its `windows=` line, where the session
    lists the nest's own window as it lists any other."""
    return b"".join(line for line in state.splitlines(keepends=True)
                    if not line.startswith(b"windows="))


def file_view(state):
    """(x, y, zoom) of a state file's content, or None."""
    keys = dict(line.split("=", 1) for line in state.decode().splitlines() if "=" in line)
    if not {"x", "y", "zoom"} <= keys.keys():
        return None
    return float(keys["x"]), float(keys["y"]), float(keys["zoom"])


def look_at(rig, x, y):
    """Pan the session's view to (x, y); returns its state file once the file
    shows that view and holds still. A session idle since its first frames
    may not have written the file at all yet: the pan makes it."""
    rig.msg("camera", x, y)
    rig.settle(rig.camera, error=WaitTimeout)
    # The file is written at most every 100 ms, on a frame, so it can miss a
    # flight's last frame until the session draws another: a nudge of the
    # pointer draws one.
    rig.inp("sleep 0.15 , move 1 0 , move -1 0")

    def there():
        view = file_view(session_state(rig))
        return view and abs(view[0] - x) <= 2 and abs(view[1] - y) <= 2

    rig.wait_for(there, f"the session's state file at {x}, {y}", error=WaitTimeout)
    return rig.settle(lambda: session_state(rig), error=WaitTimeout)


def nest_up(rig):
    rig.need("jq")
    rig.sh(f"{NESTED} up", timeout=90)
    rig.sh(f"{NESTED} setview {' '.join(map(str, NEST_VIEW))}", timeout=90)


# The nest's window opens where the session's camera already looks: under
# "center" the session pans to it and rewrites its own file.
@pytest.mark.config({"window_placement": "cursor"})
def test_a_nested_instance_leaves_the_sessions_state_file_alone(rig):
    before = look_at(rig, 40, 30)
    nest_up(rig)
    try:
        nest_view = rig.sh(f"{NESTED} view")
        # Outlasts the file's 100 ms write throttle.
        time.sleep(1)
        during = session_state(rig)
    finally:
        rig.sh(f"{NESTED} down", timeout=60)
    after = rig.wait_for(lambda: (state := session_state(rig)) and b"windows=" not in state
                         and state, "the nest's window gone from the session's file",
                         error=WaitTimeout)

    assert tuple(map(float, nest_view.split())) == NEST_VIEW, \
        f"the nest's own msg state: {nest_view!r}"
    # A write by the nest would carry its own view and outputs.
    assert (without_window_list(during), after) == (before, before), (
        f"the session's state file before the nest:\n{before.decode()}\n"
        f"while it ran:\n{during.decode()}\nafter it stopped:\n{after.decode()}")


@pytest.mark.config({"window_placement": "cursor"})
def test_while_a_nest_runs_the_sessions_file_follows_the_sessions_own_view(rig):
    look_at(rig, 40, 30)
    zoom = rig.zoom()
    nest_up(rig)
    try:
        moved = look_at(rig, -150, 80)
    finally:
        rig.sh(f"{NESTED} down", timeout=60)

    assert file_view(moved)[2] == pytest.approx(zoom), moved.decode()


def nest_window(rig):
    """The nest's window, the only one the session has."""
    windows = rig.windows()
    if len(windows) != 1:
        pytest.fail(f"expected the nest's window alone in the session: {windows}")
    return windows[0]


def inside(window, point, top=0):
    """Whether a canvas point (Y up) lies in the window's frame, at least `top` px below its upper edge."""
    (x, y), (w, h) = window["position"], window["size"]
    return abs(point[0] - x) <= w / 2 and -h / 2 <= point[1] - y <= h / 2 - top


def over_nest(rig, window):
    return inside(window, tuple(rig.cursor()["canvas"].values()), top=TITLE_BAR)


@pytest.mark.config({"window_placement": "cursor"})
def test_a_nest_answers_at_once_while_its_window_is_off_the_hosts_screen(rig):
    nest_up(rig)
    try:
        window = nest_window(rig)
        rig.msg("camera", 20000, 20000)
        rig.settle(rig.camera, error=WaitTimeout)
        output = rig.state()["outputs"][0]
        shown = {"position": output["camera"],
                 "size": [s / output["zoom"] for s in output["size"]]}
        corners = [(window["position"][0] + dx * window["size"][0] / 2,
                    window["position"][1] + dy * window["size"][1] / 2)
                   for dx in (-1, 1) for dy in (-1, 1)]
        if any(inside(shown, corner) for corner in corners):
            pytest.fail(f"the nest's window {window} still overlaps the host's view {output}")

        rig.put(LATENCY_SCRIPT, LATENCY_PROBE)
        replies = json.loads(rig.sh(f"python3 {LATENCY_SCRIPT} 6", timeout=90).splitlines()[-1])
    finally:
        rig.sh(f"{NESTED} down", timeout=60)

    # A nest that does not draw never blocks, so its camera must have moved.
    places = {round(camera) for _, camera in replies}
    if len(places) < 4:
        pytest.fail(f"the nest barely drew: {len(replies)} replies, cameras at {sorted(places)}")
    times = sorted(seconds for seconds, _ in replies)
    slowest, median = times[-1], times[len(times) // 2]
    assert slowest < SLOWEST_REPLY, (
        f"state replies of the nest, window off the host's screen: {len(replies)} of them, "
        f"slowest {slowest:.3f} s, median {median:.3f} s, limit {SLOWEST_REPLY} s")


# Runs in the guest on the nest's display: screen capture the way a recorder
# does it, wlr-screencopy `copy` into shm, two captures always in flight, each
# renewed at once when it is ready, so every frame the nest draws has one
# waiting. Prints "frames N" per frame, and once more on exit. The wire code
# is dev/rig/screencopy.py's, which launcher.py imports too.
RECORDER = """
import mmap, os, signal, struct, sys, time

from screencopy import Wayland, string, text, u32

IN_FLIGHT = 2

wl = Wayland()
offered = []
registry = wl.new_id(lambda opcode, body: opcode == 0 and offered.append(
    (struct.unpack_from("<I", body)[0], string(body, 4)[0])))
wl.send(1, 1, u32(registry))
wl.roundtrip()
names = {interface: name for name, interface in offered}


def bind(interface):
    oid = wl.new_id()
    wl.send(registry, 0, u32(names[interface]) + text(interface) + u32(1, oid))
    return oid


shm, manager, output = bind("wl_shm"), bind("zwlr_screencopy_manager_v1"), bind("wl_output")
wl.roundtrip()
frames = 0
buffers = {}
maps = []


def capture(slot):
    frame = wl.new_id()

    def on_frame(opcode, body):
        global frames
        if opcode == 0:
            fmt, width, height, stride = struct.unpack_from("<IIII", body)
            if slot not in buffers:
                size = stride * height
                fd = os.memfd_create("rig-recorder")
                os.ftruncate(fd, size)
                maps.append(mmap.mmap(fd, size))
                pool, buffer = wl.new_id(), wl.new_id()
                wl.send(shm, 0, u32(pool, size), fd=fd)
                os.close(fd)
                wl.send(pool, 0, u32(buffer, 0, width, height, stride, fmt))
                buffers[slot] = buffer
            wl.send(frame, 0, u32(buffers[slot]))
        elif opcode in (2, 3):
            if opcode == 2:
                frames += 1
                print("frames", frames, flush=True)
            wl.send(frame, 1)
            capture(slot)

    wl.handlers[frame] = on_frame
    wl.send(manager, 0, u32(frame, 0, output))


signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
for slot in range(IN_FLIGHT):
    capture(slot)
end = time.monotonic() + float(sys.argv[1])
try:
    while time.monotonic() < end:
        try:
            wl.dispatch(end)
        except TimeoutError:
            break
finally:
    print("frames", frames, flush=True)
"""


def recorder_start(rig, seconds):
    """Record the nest's screen in the guest, `seconds` at most."""
    rig.put(RECORDER_SCRIPT, RECORDER)
    rig.sh("cd /tmp && PYTHONPATH=/mnt/rig "
           "WAYLAND_DISPLAY=$(cat $XDG_RUNTIME_DIR/driftwm-nested/display) "
           f"setsid -f sh -c 'echo $$ > {RECORDER_PID}; exec python3 {RECORDER_SCRIPT} {seconds} "
           f"> {RECORDER_LOG} 2>&1'")


def recorder_frames(rig):
    """(frames so far, still recording)."""
    out = rig.sh(f"tail -n 1 {RECORDER_LOG}; kill -0 $(cat {RECORDER_PID}) 2>/dev/null "
                 "&& echo alive || echo gone").split("\n")
    last, alive = out[0].split(), out[1] == "alive"
    return (int(last[1]) if last[:1] == ["frames"] else 0), alive


def client_area(rig, window):
    """The shot's pixels of the nest's picture: its window without the host's
    title bar, 10 px inside the edges."""
    (x, y), (w, h) = window["position"], window["size"]
    left, top = to_screen(rig.state()["outputs"][0], (x - w / 2, y + h / 2), 1)
    return left + 10, top + TITLE_BAR + 10, left + w - 10, top + h - 10


def signal_nest(rig, name):
    rig.sh(f"kill -{name} $(cat {NEST_PID})")


def differing(a, b, box, tolerance=2):
    """How many pixels of `box` (x0, y0, x1, y1) differ between two shots."""
    x0, y0, x1, y1 = box
    count = 0
    for y in range(y0, y1):
        row_a, row_b = a.row(y, x0, x1), b.row(y, x0, x1)
        if row_a != row_b:
            count += sum(not near(row_a[i:i + 3], row_b[i:i + 3], tolerance)
                         for i in range(0, len(row_a), 3))
    return count


def around_pointer(point):
    """The shot's pixels where a cursor at `point` is drawn."""
    x, y = point
    return x - 6, y - 6, x + 32, y + 36


@pytest.mark.config({"window_placement": "cursor"})
def test_the_hosts_cursor_is_hidden_over_the_nest_and_shows_elsewhere(rig):
    nest_up(rig)
    try:
        window = nest_window(rig)
        client = client_area(rig, window)

        def point_at(fx, fy):
            rig.inp(f"goto-window {window['id']} {fx} {fy} , sleep 0.5")
            if not over_nest(rig, window):
                pytest.fail(f"the pointer is not over the nest's client area: {rig.cursor()}")

        def frozen_grabs(label):
            """Differing pixels between two grabs of the stopped nest with the
            pointer at two points: only the host's cursor can change them."""
            point_at(0.3, 0.5)
            signal_nest(rig, "STOP")
            first = rig.grab(f"{label}-first")
            point_at(0.7, 0.7)
            second = rig.grab(f"{label}-second")
            return differing(first, second, client)

        entered = frozen_grabs("entered")
        signal_nest(rig, "CONT")
        # The nest hides the host's cursor in answer to the pointer entering,
        # so it must run then.
        rig.inp("goto 100 1000 , sleep 0.5")
        reentered = frozen_grabs("reentered")

        def cursor_shows_at(point):
            """Whether the host's cursor is drawn at `point`, against a grab
            with the pointer elsewhere."""
            rig.inp("goto 100 1000 , sleep 0.5")
            away = rig.grab("away")
            rig.inp(f"goto {point[0]} {point[1]} , sleep 0.5")
            there = rig.grab(f"cursor-at-{point[0]}-{point[1]}")
            return differing(away, there, around_pointer(point)) > 20

        title_bar = (client[0] + 190, client[1] - 10 - TITLE_BAR // 2)
        if not (cursor_shows_at((1700, 300)) and cursor_shows_at(title_bar)):
            pytest.fail("a grab does not show the host's cursor on the canvas or the title bar")
    finally:
        signal_nest(rig, "CONT")
        rig.sh(f"{NESTED} down", timeout=60)

    assert (entered, reentered) == (0, 0), (
        "pixels of the nest's frozen client area that changed when the pointer moved over it, "
        f"after entering it and after entering it again: {entered}, {reentered}")


@pytest.mark.config({"window_placement": "cursor"})
def test_the_host_shows_the_nests_new_frames_while_something_records_the_nest(rig):
    nest_up(rig)
    try:
        window = nest_window(rig)
        client = client_area(rig, window)
        rig.inp("goto 100 1000 , sleep 0.5")
        if over_nest(rig, window):
            pytest.fail(f"the pointer is over the nest: {rig.cursor()}")

        recorder_start(rig, 60)
        rig.wait_for(lambda: recorder_frames(rig)[0] > 0 or None, "a first captured frame",
                     error=WaitTimeout)
        rig.sh(f"{NESTED} settle", timeout=60)
        before = rig.grab("nest-recorded-first")
        frames_before = recorder_frames(rig)[0]

        rig.sh(f"{NESTED} setview {' '.join(map(str, NEST_VIEW_MOVED))}", timeout=90)
        view = tuple(map(float, rig.sh(f"{NESTED} view").split()))
        if view != NEST_VIEW_MOVED:
            pytest.fail(f"the nest's view is {view}, not {NEST_VIEW_MOVED}")
        time.sleep(1)
        frames_after, _ = recorder_frames(rig)
        after = rig.grab("nest-recorded-second")
        _, recording = recorder_frames(rig)
    finally:
        rig.sh(f"kill $(cat {RECORDER_PID}) 2>/dev/null; true")
        rig.sh(f"{NESTED} down", timeout=60)

    if not recording or frames_after - frames_before < 5:
        pytest.fail(f"the recorder got {frames_after - frames_before} frames between the grabs "
                    f"(total {frames_after}), still recording: {recording}")
    changed = differing(before, after, client)
    assert changed > 0, (
        "pixels of the nest's client area that changed on the host after the nest's camera moved "
        f"while it was recorded ({frames_after - frames_before} frames captured meanwhile): "
        f"{changed}")


def nest_output_size(rig):
    state = json.loads(rig.sh(f"{NESTED} msg state --json"))["Ok"]["State"]
    return tuple(state["outputs"][0]["size"])


def nest_toplevel_sizes(rig):
    return [tuple(map(int, m)) for m in re.findall(
        r"xdg_toplevel#\d+\.configure\((\d+), (\d+), ", rig.sh(f"cat {INNER_LOG} 2>/dev/null || true"))]


def nest_current_mode(rig):
    out = rig.sh("WAYLAND_DISPLAY=$(cat $XDG_RUNTIME_DIR/driftwm-nested/display) wlr-randr")
    return [tuple(map(int, m)) for m in re.findall(r"^\s+(\d+)x(\d+) px, [\d.]+ Hz.*\bcurrent\)",
                                                   out, re.M)]


@pytest.mark.config({"window_placement": "cursor"})
def test_a_fullscreen_app_in_the_nest_follows_the_nests_window_when_the_host_resizes_it(rig):
    rig.need("wlr-randr")
    nest_up(rig)
    try:
        host = nest_window(rig)
        rig.sh(f"rm -f {INNER_LOG}; WAYLAND_DISPLAY=$(cat $XDG_RUNTIME_DIR/driftwm-nested/display) "
               f"WAYLAND_DEBUG=1 setsid -f foot --app-id rig-inner sleep 600 > {INNER_LOG} 2>&1")
        rig.sh(f"{NESTED} id rig-inner", timeout=60)
        rig.sh(f"{NESTED} act toggle-fullscreen", timeout=60)
        before = (nest_output_size(rig), rig.wait_for(
            lambda: nest_toplevel_sizes(rig)[-1:] == [nest_output_size(rig)] and nest_toplevel_sizes(rig),
            "the app configured to the nest's output", error=WaitTimeout)[-1])

        rig.msg("resize", 1000, 700, "--id", host["id"])
        expected = (1000, 700 - TITLE_BAR)
        rig.wait_for(lambda: nest_output_size(rig) == expected, "the nest's new output size",
                     error=WaitTimeout)
        rig.wait_for(lambda: nest_toplevel_sizes(rig)[-1:] == [expected],
                     "the app configured to the nest's new size")
        mode = nest_current_mode(rig)
    finally:
        rig.sh(f"{NESTED} down", timeout=60)

    assert before[0] == before[1] != expected
    assert mode == [expected]


@pytest.mark.config({"window_placement": "cursor"})
def test_a_nest_whose_output_was_turned_off_and_on_draws_again_and_can_be_recorded(rig):
    rig.need("wlr-randr")
    nest_up(rig)
    try:
        window = nest_window(rig)
        client = client_area(rig, window)
        rig.inp("goto 100 1000 , sleep 0.5")
        if over_nest(rig, window):
            pytest.fail(f"the pointer is over the nest: {rig.cursor()}")
        nest_randr = "WAYLAND_DISPLAY=$(cat $XDG_RUNTIME_DIR/driftwm-nested/display) wlr-randr"
        rig.sh(f"{nest_randr} --output winit --off")
        rig.sh(f"{nest_randr} --output winit --on")
        rig.sh(f"{NESTED} settle", timeout=60)

        recorder_start(rig, 60)
        rig.wait_for(lambda: recorder_frames(rig)[0] > 0 or None, "a first captured frame")
        before = rig.grab("nest-back-on-first")
        rig.sh(f"{NESTED} setview {' '.join(map(str, NEST_VIEW_MOVED))}", timeout=90)
        view = tuple(map(float, rig.sh(f"{NESTED} view").split()))
        if view != NEST_VIEW_MOVED:
            pytest.fail(f"the nest's view is {view}, not {NEST_VIEW_MOVED}")
        time.sleep(1)
        after = rig.grab("nest-back-on-second")
    finally:
        rig.sh(f"kill $(cat {RECORDER_PID}) 2>/dev/null; true")
        rig.sh(f"{NESTED} down", timeout=60)

    changed = differing(before, after, client)
    assert changed > 0, (
        "pixels of the nest's client area that changed on the host after the nest's camera moved, "
        f"its output turned off and on before: {changed}")

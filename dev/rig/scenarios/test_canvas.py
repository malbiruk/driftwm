"""[canvas]: a canvas with a size. The hand (drags, resizes, pans, edge-pan)
stops at the border; navigation (`msg camera`) does not; `size = "windows"`
follows the windows and calls the view back when it shrinks from under it."""

import struct
import time
import zlib

import pytest
from conftest import WaitTimeout, merge

pytestmark = pytest.mark.vm_only("every case injects input in the guest")

HALF = (1200, 650)
FIXED = {"canvas": {"size": [2 * HALF[0], 2 * HALF[1]]}}
FIXED_MOMENTUM = merge(FIXED, {"navigation": {"drift": None}})
WINDOWS = {"canvas": {"size": "windows"}}
SCREEN = (1920, 1080)
APP = ("--window-size-pixels=500x300",)
# Pixels beyond the border and at least this far from it must be black.
BLACK = 3


def rect(state):
    """left, right, top, bottom of the canvas (Y up)."""
    (x, y), (w, h) = state["canvas"]["position"], state["canvas"]["size"]
    return x - w / 2, x + w / 2, y + h / 2, y - h / 2


def edges(window):
    (x, y), (w, h) = window["position"], window["size"]
    return x - w / 2, x + w / 2, y + h / 2, y - h / 2


def inside(frame, bounds, slack=1.0):
    left, right, top, bottom = frame
    b_left, b_right, b_top, b_bottom = bounds
    return (left >= b_left - slack and right <= b_right + slack
            and top <= b_top + slack and bottom >= b_bottom - slack)


def centre_in(camera, bounds, slack=1.0):
    left, right, top, bottom = bounds
    return left - slack <= camera[0] <= right + slack and bottom - slack <= camera[1] <= top + slack


def drag(rig, wid, fx, fy, dx, dy, hold=0):
    """A move-window drag (alt + left) from a point of the window by (dx, dy)
    screen px, and `hold` seconds resting where it ends."""
    rig.inp(f"goto-window {wid} {fx} {fy}")
    start = rig.cursor()
    rig.inp(f"key-down leftalt , down left , move {dx} {dy} --steps 20 --ms 300 , "
            f"sleep {hold} , up left , key-up leftalt")
    end = rig.cursor()
    return end["x"] - start["x"], end["y"] - start["y"]


def centre_on(rig, wid):
    window = rig.window(wid)
    rig.msg("camera", "--", *window["position"])
    rig.settle(rig.camera)


def settled_window(rig, wid):
    return rig.settle(lambda: rig.window(wid))


def decode_png(data):
    """(width, height, rows of RGB bytes) of an 8-bit RGB or RGBA PNG."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos, idat, header = 8, b"", None
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        kind, body = data[pos + 4:pos + 8], data[pos + 8:pos + 8 + length]
        if kind == b"IHDR":
            header = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
        pos += 12 + length
    width, height, depth, colour, *_ = header
    assert depth == 8 and colour in (2, 6), header
    bpp = 3 if colour == 2 else 4
    raw, stride, rows, prev = zlib.decompress(idat), width * bpp, [], bytearray(width * bpp)
    for y in range(height):
        kind, line = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if kind == 1:
                line[i] = (line[i] + a) & 255
            elif kind == 2:
                line[i] = (line[i] + b) & 255
            elif kind == 3:
                line[i] = (line[i] + (a + b) // 2) & 255
            elif kind == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(bytes(line[i] for x in range(width) for i in range(x * bpp, x * bpp + 3)))
        prev = line
    return width, height, rows


@pytest.mark.config(FIXED)
@pytest.mark.parametrize("side", ["left", "right", "top", "bottom"])
def test_a_window_dragged_toward_a_border_stops_with_its_whole_frame_inside(rig, side):
    window = rig.client("rig-a", *APP)
    wid = window["id"]
    bounds = rect(rig.state())
    left, right, top, bottom = edges(window)
    # Grab on the side the window leaves behind, so the pointer stays well
    # clear of the edge-pan zone however far the window goes.
    need = {"right": bounds[1] - right, "left": left - bounds[0],
            "top": bounds[2] - top, "bottom": bottom - bounds[3]}[side]
    ask = need + 50
    fx, fy, dx, dy = {"right": (0.1, 0.5, ask, 0), "left": (0.9, 0.5, -ask, 0),
                      "top": (0.5, 0.9, 0, -ask), "bottom": (0.5, 0.1, 0, ask)}[side]
    pointer_end = (SCREEN[0] / 2 + (fx - 0.5) * window["size"][0] + dx,
                   SCREEN[1] / 2 + (fy - 0.5) * window["size"][1] + dy)
    if not (110 < pointer_end[0] < 1810 and 110 < pointer_end[1] < 970):
        pytest.fail(f"the drag would end at {pointer_end}, in the edge-pan zone")

    moved = drag(rig, wid, fx, fy, dx, dy)

    after = settled_window(rig, wid)
    frame = edges(after)
    assert inside(frame, bounds), (frame, bounds)
    touched = {"left": frame[0] - bounds[0], "right": bounds[1] - frame[1],
               "top": bounds[2] - frame[2], "bottom": frame[3] - bounds[3]}[side]
    assert abs(touched) <= 1, f"{side}: {touched} px short of the border, frame {frame}"
    assert abs(moved[0] if side in ("left", "right") else moved[1]) >= ask - 1
    assert after["size"] == window["size"]


@pytest.mark.config(FIXED_MOMENTUM)
def test_a_touchpad_pan_flung_at_a_corner_ends_with_the_view_centre_on_it(rig):
    rig.inp("goto 960 540")
    for _ in range(5):
        rig.inp("pad-scroll -30 30 --flick --ms 150")
        rig.settle(rig.camera, interval=0.3)
    camera = rig.settle(rig.camera, interval=0.3)
    bounds = rect(rig.state())
    assert centre_in(camera, bounds), (camera, bounds)
    assert camera[0] == pytest.approx(bounds[1], abs=1), (camera, bounds)
    assert camera[1] == pytest.approx(bounds[2], abs=1), (camera, bounds)

    rig.inp("pad-scroll -30 30 --flick --ms 150")
    assert rig.settle(rig.camera, interval=0.3) == pytest.approx(camera, abs=0.5)


@pytest.mark.config(FIXED)
@pytest.mark.parametrize("side", ["right", "bottom"])
def test_dragging_a_window_against_the_screen_edge_ends_inside_the_canvas(rig, side):
    window = rig.client("rig-a", *APP)
    bounds = rect(rig.state())
    # Past the edge-pan zone, and held long enough to reach the far border.
    dx, dy = {"right": (945, 0), "bottom": (0, 525)}[side]

    drag(rig, window["id"], 0.5, 0.5, dx, dy, hold=5)

    after = settled_window(rig, window["id"])
    camera = rig.settle(rig.camera, interval=0.3)
    assert inside(edges(after), bounds), (edges(after), bounds)
    assert centre_in(camera, bounds), (camera, bounds)
    if side == "right":
        assert camera[0] == pytest.approx(bounds[1], abs=1)
        assert edges(after)[1] == pytest.approx(bounds[1], abs=1)
    else:
        assert camera[1] == pytest.approx(bounds[3], abs=1)
        assert edges(after)[3] == pytest.approx(bounds[3], abs=1)


@pytest.mark.config(FIXED)
def test_resizing_a_window_by_its_edges_stops_at_the_border(rig):
    # wev, not foot: foot rounds an interactive resize to whole cells.
    wev = rig.wev()
    bounds = rect(rig.state())
    window = rig.window(wev.id)
    width, height = window["size"]
    # Leaves 120 px to the right border and 90 to the bottom one.
    rig.msg("move", "--id", wev.id, "--", round(bounds[1] - width / 2 - 120), round(bounds[3] + height / 2 + 90))
    before = settled_window(rig, wev.id)
    centre_on(rig, wev.id)
    assert bounds[1] - edges(before)[1] == pytest.approx(120, abs=1)
    assert edges(before)[3] - bounds[3] == pytest.approx(90, abs=1)

    # The bottom-right quarter takes the right and bottom edges.
    rig.inp(f"goto-window {wev.id} 0.8 0.8 , key-down leftalt , down right , "
            "move 300 250 --steps 20 --ms 300 , up right , key-up leftalt")

    after = settled_window(rig, wev.id)
    frame = edges(after)
    assert inside(frame, bounds), (frame, bounds)
    assert frame[1] == pytest.approx(bounds[1], abs=1), (frame, bounds)
    assert frame[3] == pytest.approx(bounds[3], abs=1), (frame, bounds)
    assert frame[0] == pytest.approx(edges(before)[0], abs=1)
    assert frame[2] == pytest.approx(edges(before)[2], abs=1)
    assert after["size"][0] < before["size"][0] + 300
    assert after["size"][1] < before["size"][1] + 250


def grow_beside_a_snapped_neighbour(rig):
    """Two windows 12 px apart on one row, the right one flush with where a
    1200 px half-width border would be; the left one's right edge dragged 150
    px toward the right one. Returns both windows before and after."""
    first, second = rig.wev(), rig.wev()
    rig.msg("move", "--id", second.id, "--", 880, 0)
    right = settled_window(rig, second.id)
    rig.msg("move", "--id", first.id, "--",
            round(edges(right)[0] - 12 - rig.window(first.id)["size"][0] / 2), 0)
    left = settled_window(rig, first.id)
    centre_on(rig, first.id)

    rig.inp(f"goto-window {first.id} 0.95 0.5 , key-down leftalt , down right , "
            "move 150 0 --steps 20 --ms 300 , up right , key-up leftalt")

    return left, settled_window(rig, first.id), right, settled_window(rig, second.id)


def test_without_a_border_growing_a_window_pushes_its_snapped_neighbour(rig):
    left, now_left, right, now_right = grow_beside_a_snapped_neighbour(rig)

    assert now_left["size"][0] > left["size"][0] + 100, (left, now_left)
    assert now_right["position"][0] > right["position"][0] + 100, (right, now_right)


@pytest.mark.config(FIXED)
def test_growing_a_window_whose_snapped_neighbour_touches_the_border_does_not_push_it_out(rig):
    bounds = rect(rig.state())
    left, now_left, right, now_right = grow_beside_a_snapped_neighbour(rig)

    assert edges(right)[1] == pytest.approx(bounds[1], abs=1), "the neighbour did not start at the border"
    assert inside(edges(now_right), bounds), (edges(now_right), bounds)
    assert inside(edges(now_left), bounds), (edges(now_left), bounds)
    assert edges(now_left)[1] <= edges(now_right)[0] + 1, "the grown window runs over its neighbour"
    assert now_right["position"] == right["position"], "the neighbour moved"


@pytest.mark.config(FIXED)
def test_navigation_lands_outside_and_a_pan_there_moves_the_view_only_inward(rig):
    far = (HALF[0] + 3000, HALF[1] + 2000)
    rig.msg("camera", "--", *far)
    assert rig.settle(rig.camera) == pytest.approx(far, abs=1)
    rig.inp("goto 960 540")

    # The view goes with the fingers' x against them and their y along them.
    rig.inp("pad-scroll -30 0")
    assert rig.settle(rig.camera)[0] <= far[0] + 0.5
    rig.inp("pad-scroll 0 30")
    assert rig.settle(rig.camera)[1] <= far[1] + 0.5
    outward = rig.camera()
    assert outward == pytest.approx(far, abs=1), "an outward pan moved the view"

    rig.inp("pad-scroll 30 0")
    inward_x = rig.settle(rig.camera)
    assert inward_x[0] < far[0] - 100, inward_x
    assert inward_x[1] == pytest.approx(far[1], abs=1)
    rig.inp("pad-scroll 0 -30")
    inward_y = rig.settle(rig.camera)
    assert inward_y[1] < far[1] - 100, inward_y


def screenshot_region(rig, x, y, w, h):
    png = rig.sh_bytes(f"driftwm msg screenshot region {x} {y} {w} {h} -o -", timeout=60)
    return decode_png(png)


@pytest.mark.config(FIXED)
def test_a_canvas_screenshot_across_the_border_is_black_beyond_it(rig):
    colour = "c02060"
    rig.client("rig-a", *APP, "-o", rig.foot_background(colour))
    wid = rig.windows()[0]["id"]
    bounds = rect(rig.state())
    # Flush against the right border, so the window sits just inside it.
    rig.msg("move", "--id", wid, "--", round(bounds[1] - rig.window(wid)["size"][0] / 2), 0)
    window = settled_window(rig, wid)
    assert edges(window)[1] == pytest.approx(bounds[1], abs=1)

    # X Y is the middle of the region, Y up: 250 px inside the border and
    # 150 beyond it.
    centre_x = bounds[1] - 50
    width, height, rows = screenshot_region(rig, round(centre_x), 0, 400, 400)

    border = width // 2 + 50
    assert (width, height) == (400, 400)
    beyond = [row[3 * x:3 * x + 3] for row in rows for x in range(border + 3, width)]
    lit = [p for p in beyond if max(p) > BLACK]
    assert not lit, f"{len(lit)} of {len(beyond)} pixels beyond the border are not black"
    want = bytes.fromhex(colour)
    window_pixels = [rows[y][3 * x:3 * x + 3] for y in range(100, 300) for x in range(border - 100, border - 3)]
    share = sum(all(abs(a - b) <= 8 for a, b in zip(p, want)) for p in window_pixels) / len(window_pixels)
    assert share > 0.5, f"the window fills {share:.0%} of its patch inside the border"


@pytest.mark.config(FIXED)
def test_the_screen_shows_black_beyond_the_border_and_a_line_along_it(rig):
    rig.inp("goto 100 540")
    rig.msg("camera", "--", HALF[0] - 200, 0)
    rig.settle(rig.camera)
    state = rig.state()
    output = state["outputs"][0]
    border_x = SCREEN[0] / 2 + (HALF[0] - output["camera"][0])

    image = rig.grab("canvas-border")

    scale = image.width / output["size"][0]
    column = round(border_x * scale)
    rows = range(120, image.height - 120)
    beyond = [image.pixel(x, y) for y in rows for x in range(column + 3, image.width - 8)]
    assert max(max(p) for p in beyond) <= BLACK, "something shows beyond the border"
    inside_lit = [image.pixel(x, y) for y in rows for x in range(column - 300, column - 4)]
    assert max(max(p) for p in inside_lit) > 100, "the canvas inside the border is blank"
    line = [max(max(image.pixel(x, y)) for y in rows) for x in range(column - 4, column + 4)]
    greys = [v for v in line if 60 <= v <= 220]
    assert greys, f"no line along the border at x={column}: column maxima {line}"
    grey_columns = [x for x in range(column - 4, column + 4)
                    if sum(60 <= max(image.pixel(x, y)) <= 220 for y in rows) > 0.9 * len(rows)]
    assert grey_columns, f"no column near x={column} is a line from top to bottom: {line}"


def windows_rect(rig):
    state = rig.state()
    assert state["canvas"]["mode"] == "Windows", state["canvas"]
    return rect(state)


@pytest.mark.config(WINDOWS)
def test_a_windows_canvas_holds_every_frame_and_grows_where_a_window_is_dragged_out(rig):
    first, second = rig.client("rig-a", *APP), rig.client("rig-b", *APP)
    bounds = windows_rect(rig)
    for wid in (first["id"], second["id"]):
        assert inside(edges(rig.window(wid)), bounds), (edges(rig.window(wid)), bounds)
    assert bounds[1] - bounds[0] >= SCREEN[0] and bounds[2] - bounds[3] >= SCREEN[1], bounds

    centre_on(rig, second["id"])
    before = settled_window(rig, second["id"])
    moved = drag(rig, second["id"], 0.5, 0.5, 800, 0)

    after = settled_window(rig, second["id"])
    grown = windows_rect(rig)
    assert after["position"][0] - before["position"][0] == pytest.approx(moved[0], abs=1)
    assert after["position"][0] - before["position"][0] >= 790, "the window was held back"
    assert inside(edges(after), grown), (edges(after), grown)
    assert grown[1] > bounds[1], (bounds, grown)


@pytest.mark.config(WINDOWS)
def test_the_view_follows_a_dragged_out_window_and_flies_back_when_it_closes(rig):
    first, second = rig.client("rig-a", *APP), rig.client("rig-b", *APP)
    centre_on(rig, second["id"])
    drag(rig, second["id"], 0.5, 0.5, 945, 0, hold=3)
    followed = rig.settle(rig.camera, interval=0.3)
    far = settled_window(rig, second["id"])
    assert followed[0] > 1500, f"edge-pan did not carry the view: {followed}"
    assert centre_in(followed, windows_rect(rig))

    rig.run("msg", "close", "--id", str(second["id"]))
    deadline = time.monotonic() + 8
    camera, bounds = followed, None
    while time.monotonic() < deadline:
        time.sleep(0.25)
        state = rig.state()
        camera, bounds = tuple(state["camera"]), rect(state)
        if len(state["windows"]) == 1 and centre_in(camera, bounds):
            break
    # Where the box ended up: with the one window left it is far from where
    # the view was, so the view did have to move.
    assert len(rig.windows()) == 1
    assert far["position"][0] > bounds[1], "the closed window was inside the final rect"
    assert followed[0] > bounds[1], (followed, bounds)
    camera = rig.settle(rig.camera, interval=0.3)
    bounds = windows_rect(rig)
    assert centre_in(camera, bounds), f"the view stayed outside: centre {camera}, rect {bounds}"


@pytest.mark.config(WINDOWS)
def test_a_view_navigation_left_outside_stays_when_an_unrelated_window_closes(rig):
    rig.client("rig-a", *APP)
    second = rig.client("rig-b", *APP)
    centre_on(rig, second["id"])
    drag(rig, second["id"], 0.5, 0.5, 800, 0)
    settled_window(rig, second["id"])
    bounds = windows_rect(rig)
    far = (bounds[1] + 3000, 0)
    rig.msg("camera", "--", *far)
    assert rig.settle(rig.camera) == pytest.approx(far, abs=1)
    time.sleep(1.5)
    assert rig.camera() == pytest.approx(far, abs=1), "the view flew without a window closing"

    rig.run("msg", "close", "--id", str(second["id"]))
    rig.wait_for(lambda: len(rig.windows()) == 1, "the window to close", error=WaitTimeout)
    shrunk = windows_rect(rig)
    assert shrunk[1] < bounds[1], "closing the window did not shrink the rect"
    time.sleep(3)

    assert rig.camera() == pytest.approx(far, abs=1)


def apart(rig, *second_args):
    """Two foot windows far apart on a "windows" canvas: one near x = -200,
    one near x = 3000, the second one focused with the view centred on it."""
    first, second = rig.client("rig-a", *APP), rig.client("rig-b", *APP, *second_args)
    rig.msg("move", "--id", first["id"], "--", -200, 0)
    rig.msg("move", "--id", second["id"], "--", 3000, 0)
    rig.settle(lambda: (rig.window(first["id"]), rig.window(second["id"])))
    rig.msg("camera", "--", 3000, 0)
    rig.settle(rig.state)
    return first, second


def assert_fills_the_screen(rig, wid, what):
    """The window's frame is the output's whole view, and the view's centre
    is the window's centre."""
    state = rig.settle(rig.state, interval=0.3)
    time.sleep(1.5)
    state = rig.state()
    window = next(w for w in state["windows"] if w["id"] == wid)
    output = state["outputs"][0]
    assert window["size"] == output["size"], (what, window["size"], output["size"])
    assert window["position"] == pytest.approx(output["camera"], abs=1), (
        what, window["position"], output["camera"])
    assert state["camera"] == pytest.approx(output["camera"], abs=0.01)
    return state


@pytest.mark.config(WINDOWS)
def test_fitting_the_right_most_window_of_a_wide_box_fills_the_screen_and_unfit_restores_it(rig):
    first, second = apart(rig)
    before = rig.window(second["id"])
    assert before["is_focused"], "the second window is not focused"
    assert rect(rig.state())[1] - rect(rig.state())[0] > SCREEN[0] + 1000, "the box is not wide"

    rig.msg("action", "maximize-window")

    state = assert_fills_the_screen(rig, second["id"], "fit")
    assert centre_in(tuple(state["camera"]), rect(state)), (state["camera"], rect(state))

    rig.msg("action", "maximize-window")

    rig.settle(rig.state, interval=0.3)
    time.sleep(1.5)
    after = rig.window(second["id"])
    assert (after["position"], after["size"]) == (before["position"], before["size"]), (before, after)


@pytest.mark.config(WINDOWS)
def test_the_clients_own_maximize_fills_the_screen_like_a_fit_and_restores(rig):
    # A double click on a GTK header bar is the client's own maximize request;
    # foot has no key for one.
    first = rig.client("rig-a", *APP)
    rig.spawn(["gtk4-demo"])
    second = rig.wait_window(app_id="org.gtk.Demo4")
    rig.msg("move", "--id", first["id"], "--", -200, 0)
    rig.msg("move", "--id", second["id"], "--", 3000, 0)
    rig.settle(lambda: (rig.window(first["id"]), rig.window(second["id"])))
    rig.msg("camera", "--", 3000, 0)
    rig.settle(rig.state)
    before = rig.window(second["id"])
    assert before["is_focused"], "the second window is not focused"

    rig.inp(f"goto-window {second['id']} 0.5 0.03 , click left , sleep 0.1 , click left")

    assert_fills_the_screen(rig, second["id"], "maximize")

    rig.inp(f"goto-window {second['id']} 0.5 0.015 , click left , sleep 0.1 , click left")

    rig.settle(rig.state, interval=0.3)
    time.sleep(1.5)
    after = rig.window(second["id"])
    assert (after["position"], after["size"]) == (before["position"], before["size"]), (before, after)


@pytest.mark.config(WINDOWS)
def test_growing_the_right_most_window_with_the_view_at_the_right_wall_does_not_move_the_view(rig):
    first, second = rig.wev(), rig.wev()
    rig.msg("move", "--id", first.id, "--", -200, 0)
    rig.msg("move", "--id", second.id, "--", 3000, 0)
    rig.settle(lambda: (rig.window(first.id), rig.window(second.id)))
    rig.msg("camera", "--", 3000, 0)
    rig.settle(rig.state)
    assert rig.window(second.id)["is_focused"], "the second window is not focused"
    rig.inp("goto 100 100")
    for _ in range(4):
        rig.inp("pad-scroll -30 0 --flick --ms 150")
        rig.settle(rig.camera, interval=0.3)
    wall = rig.settle(rig.camera, interval=0.3)
    bounds = windows_rect(rig)
    assert wall[0] == pytest.approx(bounds[1], abs=1), f"the view is not at the wall: {wall}, {bounds}"
    width = rig.window(second.id)["size"][0]

    rig.msg("action", "grow-window", "right")

    rig.settle(rig.state, interval=0.3)
    time.sleep(1.5)
    assert rig.window(second.id)["size"][0] > width, "the window did not grow"
    assert rig.camera() == pytest.approx(wall, abs=1), (wall, rig.camera())


@pytest.mark.config(FIXED)
def test_fitting_a_window_near_the_right_border_fills_the_screen_inside_the_canvas_and_unfit_restores_it(rig):
    window = rig.client("rig-a", *APP)
    wid = window["id"]
    bounds = rect(rig.state())
    rig.msg("move", "--id", wid, "--", 5000, 0)
    before = settled_window(rig, wid)
    assert edges(before)[1] == pytest.approx(bounds[1], abs=1)
    rig.msg("camera", "--", *before["position"])
    rig.settle(rig.camera)

    rig.msg("action", "maximize-window")

    state = assert_fills_the_screen(rig, wid, "fit")
    assert inside(edges(rig.window(wid)), bounds), (edges(rig.window(wid)), bounds)
    assert centre_in(tuple(state["camera"]), bounds), (state["camera"], bounds)

    rig.msg("action", "maximize-window")

    rig.settle(rig.state, interval=0.3)
    time.sleep(1.0)
    after = rig.window(wid)
    assert (after["position"], after["size"]) == (before["position"], before["size"]), (before, after)

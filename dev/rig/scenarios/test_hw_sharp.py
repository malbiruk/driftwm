"""A terminal's text is sharp at once after zoom-reset, with no input of
any kind: the zoom's last drawn frame is at zoom 1, and the window's pixels
then equal a shot taken before any zoom.

A grim shot makes the compositor draw a frame for it, so no shot is taken
until the zoom is over: which frames the screen got comes from the
snapshots, one per drawn frame. None is sent when the zoom moved less than
a thousandth from the one the state file last took, which a landing
sometimes is, so a reset whose last snapshot is that close to 1 says
nothing and runs again, up to ATTEMPTS times."""

import json

import pytest
from conftest import foot

pytestmark = pytest.mark.hw

APP = ("rig-sharp", "202020")
TEXT = "for i in $(seq 1 30); do echo \"$i the quick brown fox jumps over the lazy dog 0O1lI\"; done; sleep 600"
ZOOMED = 0.5
TRACE_SECONDS = 2
ATTEMPTS = 4
SHOTS = "/tmp/rig-sharp"
# Per shot, how many pixels of a rectangle differ from the same rectangle of
# the first shot, read in the session: whole frames would cost megabytes
# each to fetch.
DIFFER = r"""
import json, sys

def load(path):
    with open(path, "rb") as f:
        data = f.read()
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        end = pos
        while not data[end:end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    return int(fields[1]), data, pos + 1

def rows(path, x0, y0, x1, y1):
    w, data, base = load(path)
    return [data[base + (y * w + x0) * 3:base + (y * w + x1) * 3] for y in range(y0, y1)]

rect, paths = json.loads(sys.argv[1]), sys.argv[2:]
reference = rows(paths[0], *rect)
out = {}
for path in paths:
    count = 0
    for a, b in zip(rows(path, *rect), reference):
        if a != b:
            count += sum(a[i:i + 3] != b[i:i + 3] for i in range(0, len(a), 3))
    out[path] = count
print(json.dumps(out))
"""


def window_rect(output, window, scale):
    """The window's pixels in a shot, inset a pixel against rounding at its
    edges: (x0, y0, x1, y1)."""
    (cx, cy), zoom, (width, height) = output["camera"], output["zoom"], output["size"]
    (x, y), (w, h) = window["position"], window["size"]
    left = (width / 2 + (x - w / 2 - cx) * zoom) * scale
    top = (height / 2 - (y + h / 2 - cy) * zoom) * scale
    return [round(left) + 1, round(top) + 1,
            round(left + w * zoom * scale) - 1, round(top + h * zoom * scale) - 1]


def reset(rig, camera):
    rig.msg("zoom", ZOOMED)
    rig.wait_for(lambda: rig.output_info()["zoom"] == ZOOMED, f"zoom {ZOOMED}")
    rig.settle(rig.state)
    trace = rig.trace(TRACE_SECONDS, launch="driftwm msg action zoom-reset", flips=True)
    (launched,) = [r["t"] for r in trace if "launched" in r]
    views = [(t, rig.output_info(s)["zoom"], tuple(rig.output_info(s)["camera"]))
             for t, s in trace.states() if t >= launched]
    landed = next((t for t, zoom, at in views if zoom == 1 and at == camera), None)
    screen = trace.screen_of(launched, views[-1][0] if views else launched)
    flips = [t for t, crtc in trace.flips() if crtc == screen]
    return {
        "last": list(views[-1][1:]) if views else None,
        "landed_s": None if landed is None else round(landed - launched, 3),
        "frames_to_zoom_1": None if landed is None else sum(1 for t in flips if launched < t <= landed + 0.03),
        "flips_after_landing": None if landed is None else sum(1 for t in flips if t > landed + 0.03),
    }


def test_a_terminals_text_is_sharp_from_the_first_frame_after_zoom_reset(rig):
    rig.spawn(foot(*APP, "sh", "-c", TEXT))
    window = rig.wait_window(app_id=APP[0])
    rig.cursor_to(rig.output)
    rig.msg("camera", "--", *window["position"])
    rig.msg("zoom", 1)
    before = rig.settle(rig.state, interval=0.5)
    output = rig.output_info(before)
    camera = tuple(output["camera"])
    rig.sh(f"rm -rf {SHOTS} && mkdir -p {SHOTS} && grim -o {rig.output} -t ppm {SHOTS}/never-zoomed.ppm")
    scale = int(rig.sh(f"head -c 64 {SHOTS}/never-zoomed.ppm | tr -s ' \\n' ' ' | cut -d' ' -f2")) / output["size"][0]
    window = next(w for w in before["windows"] if w["id"] == window["id"])
    rect = window_rect(output, window, scale)

    rig.msg("zoom", ZOOMED)
    rig.settle(rig.state)
    rig.sh(f"grim -o {rig.output} -t ppm {SHOTS}/zoomed.ppm")
    resets = []
    for _ in range(ATTEMPTS):
        resets.append(reset(rig, camera))
        if resets[-1]["landed_s"] is not None:
            break
    rig.sh(f"grim -o {rig.output} -t ppm {SHOTS}/after.ppm")
    after = rig.output_info()
    seen = json.loads(rig.sh(
        f"python3 - {json.dumps(json.dumps(rect))} {SHOTS}/never-zoomed.ppm {SHOTS}/zoomed.ppm {SHOTS}/after.ppm",
        stdin=DIFFER, timeout=120))
    rig.sh(f"rm -rf {SHOTS}")
    record = {"rect": rect, "camera": [camera, after["camera"]], "resets": resets,
              "zoomed_differing_pixels": seen[f"{SHOTS}/zoomed.ppm"],
              "after_differing_pixels": seen[f"{SHOTS}/after.ppm"]}
    (rig.artifacts / "hw-sharp.json").write_text(json.dumps(record, indent=1))
    why = json.dumps(record)

    assert record["zoomed_differing_pixels"] > 1000, f"the zoom did not change the window's pixels: {why}"
    for r in resets:
        assert r["last"] and r["last"][0] == pytest.approx(1, abs=0.001), f"the reset stopped short: {why}"
    assert resets[-1]["landed_s"] is not None, f"no frame drawn at zoom 1 in {ATTEMPTS} resets: {why}"
    assert record["after_differing_pixels"] == 0, f"the text is not the never-zoomed text: {why}"

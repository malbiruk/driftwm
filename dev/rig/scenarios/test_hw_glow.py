"""The glow example of docs/shaders.md as the wallpaper: lit while the view
moves, back to rest within about a twentieth of a second of the move's
end, idle after that, and the same on every output whatever its refresh
rate. The moves come through IPC: a camera flight on each output, shot
throughout, then a jump, which stops the view dead at full speed. A grim
shot makes the compositor draw a frame for it, so what the screen itself
showed after the jump comes from its page flips, watched with no shot
taken: frames until the glow has eased out, then none."""

import json

import pytest
from conftest import MODE_LINE, merge
from test_hw_shaders import doc_shaders, load

pytestmark = pytest.mark.hw

GLOW = "shaders.md#example-a-glow-while-the-view-moves"
# Canvas px: a flight's first half runs far past the example's full
# strength, 3000 px/s.
FLIGHT = 20000
JUMP = 5000
# The velocities ease to zero over 50 ms after the view stops, and the
# frame that draws them at zero is the screen's last: the first one composed
# 50 ms after the landing frame was. That composing starts up to a render's
# time before the landing's snapshot, which a slow renderer stretches to
# about 20 ms; a compositor that stopped at the landing flips at about 0.
EASED = 0.03
IDLE_BY = 0.2
# How far a corner brightens at the least to count as lit: the example's full
# glow there is about 125 levels of blue.
LIT = 30
REST_TOLERANCE = 2
# Two outputs' strongest glow, both at full strength, may differ this much.
SAME_GLOW = 6
TRACE_SECONDS = 3
SETTLE_SECONDS = 2
IDLE_SECONDS = 10
# At rest a compositor with no client wakes about once a second.
IDLE_CPU = 0.5
IDLE_WAKEUPS = 3
SHOTS = "/tmp/rig-glow"
# The four corner pixels of every shot in a directory, read in the session:
# fetching each whole frame would cost megabytes a shot.
CORNERS = r"""
import json, os, sys
out = {}
for name in sorted(os.listdir(sys.argv[1])):
    path = os.path.join(sys.argv[1], name)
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
    w, h, base = int(fields[1]), int(fields[2]), pos + 1
    px = lambda x, y: list(data[base + (y * w + x) * 3:base + (y * w + x) * 3 + 3])
    out[path] = [px(2, 2), px(w - 3, 2), px(2, h - 3), px(w - 3, h - 3)]
print(json.dumps(out))
"""
# CPU share of one core, and voluntary wakeups per second of the main thread
# and of all threads, of the session's compositor over a span.
IDLE = r"""
pid=$(pgrep -o -x -u "$(id -u)" driftwm) || exit 1
hz=$(getconf CLK_TCK)
cpu() { awk '{print $14 + $15}' /proc/$pid/stat; }
main() { awk '/^voluntary_ctxt_switches/{print $2}' /proc/$pid/status; }
all() { cat /proc/$pid/task/*/status | awk '/^voluntary_ctxt_switches/{s += $2} END{print s}'; }
c0=$(cpu); m0=$(main); a0=$(all); t0=$EPOCHREALTIME
sleep "$1"
c1=$(cpu); m1=$(main); a1=$(all); t1=$EPOCHREALTIME
awk -v c=$((c1 - c0)) -v m=$((m1 - m0)) -v a=$((a1 - a0)) -v t0="$t0" -v t1="$t1" -v hz="$hz" \
    'BEGIN{s = t1 - t0; printf "{\"cpu\": %.3f, \"main\": %.2f, \"all\": %.2f}\n", 100 * c / hz / s, m / s, a / s}'
"""


def glow_source():
    found = dict(doc_shaders())
    if GLOW not in found:
        pytest.fail(f"no {GLOW} in docs/shaders.md: run from a checkout, or set RIG_SOURCES")
    return found[GLOW]


def corners(rig, directory):
    return json.loads(rig.sh(f"python3 - {directory}", stdin=CORNERS))


def lit(seen, rest):
    return any(c[2] - r[2] >= LIT for c, r in zip(seen, rest))


def at_rest(seen, rest):
    return all(abs(a - b) <= REST_TOLERANCE for c, r in zip(seen, rest) for a, b in zip(c, r))


def output_camera(state, name):
    return next(tuple(o["camera"]) for o in state["outputs"] if o["name"] == name)


def move(rig, name, distance, shots):
    """One IPC camera move on `name`: when it left and when it landed, and
    either grim shots of it throughout or the screen's flips."""
    rig.cursor_to(name)
    start = output_camera(rig.state(), name)
    target = (start[0] + distance, start[1])
    directory = f"{SHOTS}/{name}"
    rig.sh(f"rm -rf {directory}")
    trace = rig.trace(TRACE_SECONDS, launch=f"driftwm msg camera -- {target[0]:g} {target[1]:g}",
                      grab=(name, directory) if shots else None, flips=not shots)
    cameras = [(t, output_camera(s, name)) for t, s in trace.states()]
    moving = [t for t, camera in cameras if camera != start]
    assert moving, f"{name}: the camera never left {start}"
    # The last snapshot is the landing, or within half a pixel of it when
    # the landing sent none.
    landing, last = cameras[-1]
    assert last == pytest.approx(target, abs=0.5), f"{name}: the move stopped at {last}, not {target}"
    return moving[0], landing, trace


def flight(rig, name, rest):
    began, landing, trace = move(rig, name, FLIGHT, shots=True)
    directory = f"{SHOTS}/{name}"
    seen = corners(rig, directory)
    rig.sh(f"rm -rf {directory}")
    during = [seen[path] for t0, t1, path in trace.grabs() if t0 >= began and t1 <= landing]
    return {
        "moved_s": round(landing - began, 3),
        "shots_during": len(during),
        "lit_during": sum(lit(c, rest) for c in during),
        "brightest": max(during, key=lambda c: sum(p[2] for p in c), default=None),
    }


def jump(rig, name, rest):
    """The flips of the CRTC that flipped most during the jump, from its
    landing, and a shot taken after them all."""
    began, landing, trace = move(rig, name, JUMP, shots=False)
    crtc = trace.screen_of(began, landing + IDLE_BY)
    after = [round(t - landing, 3) for t, c in trace.flips() if c == crtc and t > landing]
    rig.sh(f"rm -rf {SHOTS}/after && mkdir -p {SHOTS}/after && grim -o {name} -t ppm {SHOTS}/after/000.ppm")
    (shot,) = corners(rig, f"{SHOTS}/after").values()
    return {"crtc": crtc, "flips_after_landing_s": after, "rest_after": at_rest(shot, rest),
            "shot_after": shot}


def test_the_glow_example_lights_while_the_view_moves_rests_after_and_idles(rig):
    outputs = [o["name"] for o in rig.state()["outputs"]]
    home = rig.cursor()["output"]
    source = glow_source()
    load(rig, "glow.glsl", source)
    rests, flights, jumps = {}, {}, {}
    try:
        for name in outputs:
            rig.sh(f"rm -rf {SHOTS}/rest && mkdir -p {SHOTS}/rest && "
                   f"grim -o {name} -t ppm {SHOTS}/rest/000.ppm")
            (rests[name],) = corners(rig, f"{SHOTS}/rest").values()
            flights[name] = flight(rig, name, rests[name])
        # A camera_speed of 1 lands a move in one frame: the view stops dead
        # at a speed far past full strength, and only the easing ends the glow.
        rig.config = merge(rig.config, {"navigation": {"camera_speed": 1}})
        load(rig, "glow.glsl", source)
        for name in outputs:
            jumps[name] = jump(rig, name, rests[name])
        rig.sh(f"rm -rf {SHOTS}; sleep {SETTLE_SECONDS}")
        idle = json.loads(rig.sh(f"bash -s {IDLE_SECONDS}", stdin=IDLE, timeout=IDLE_SECONDS + 30))
    finally:
        for name in outputs:
            rig.cursor_to(name)
            rig.msg("camera", "--", 0, 0)
        rig.cursor_to(home)
    modes = {m[1]: int(m[4]) for m in map(MODE_LINE.search, rig.logs()) if m}
    record = {"refresh_hz": modes, "rest": rests, "flight": flights, "jump": jumps, "idle": idle}
    (rig.artifacts / "hw-glow.json").write_text(json.dumps(record, indent=1))
    why = json.dumps(record)

    for name in outputs:
        assert flights[name]["lit_during"] > 0, f"{name}: no shot lit during the flight: {why}"
        after = jumps[name]["flips_after_landing_s"]
        assert after and after[-1] >= EASED, (
            f"{name}: the screen's last frame came before the glow eased out: {why}")
        assert after[-1] <= IDLE_BY, f"{name}: still drawing {IDLE_BY:g} s after the jump: {why}"
        assert jumps[name]["rest_after"], f"{name}: not at rest after the jump: {why}"
    brightest = [flights[name]["brightest"] for name in outputs]
    assert all(abs(a - b) <= SAME_GLOW for c in brightest for d in brightest
               for p, q in zip(c, d) for a, b in zip(p, q)), (
        f"the outputs glow differently at full strength: {why}")
    assert idle["cpu"] <= IDLE_CPU and idle["main"] <= IDLE_WAKEUPS, (
        f"the compositor does not idle after the glow: {why}")

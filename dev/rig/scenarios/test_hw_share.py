"""A screen share right after a fresh start, with no pan or zoom: every
frame whole from the first while a terminal prints, and a second share
started at once is whole too. The share is dev/rig/screencopy.py, the
wlr-screencopy dmabuf path a portal share takes: copy_with_damage into a
pool of buffers used in turn, each buffer marked before its first use, and
every frame held against a grim shot of the same output outside the
terminal."""

import json

import pytest
from conftest import RIG, foot

pytestmark = pytest.mark.hw

PRINTER = ("rig-share", "202020")
PRINT = "i=0; while :; do i=$((i+1)); echo \"$i the quick brown fox jumps over the lazy dog\"; sleep 0.03; done"
RECORD_SECONDS = 5
RECORDINGS = 2
POOL = 3
# Shot pixels around the terminal left out of the comparison: its edges and
# shadow.
MARGIN = 48
# Frames each recording must have, at the least, for "every frame" to mean
# something: the terminal prints about thirty lines a second.
FRAMES = 20
# A sampled pixel outside the terminal may differ from the shot in this
# share of the samples at the most: none should.
MISMATCH = 0.001
RESTART_SECONDS = 240
SHOTS = "/tmp/rig-share"


def shot_rect(output, window, scale):
    (cx, cy), zoom, (width, height) = output["camera"], output["zoom"], output["size"]
    (x, y), (w, h) = window["position"], window["size"]
    left = (width / 2 + (x - w / 2 - cx) * zoom) * scale
    top = (height / 2 - (y + h / 2 - cy) * zoom) * scale
    return [max(0, round(left) - MARGIN), max(0, round(top) - MARGIN),
            round(left + w * zoom * scale) + MARGIN, round(top + h * zoom * scale) + MARGIN]


@pytest.mark.seconds(RESTART_SECONDS + 120)
def test_a_screen_share_after_a_fresh_start_is_whole_from_its_first_frame_and_so_is_the_next(rig):
    rig.run("restart", timeout=RESTART_SECONDS)
    rig.wait_outputs(rig.output_count)
    rig.spawn(foot(*PRINTER, "sh", "-c", PRINT))
    window = rig.wait_window(app_id=PRINTER[0])
    state = rig.state()
    output = rig.output_info(state)
    rig.sh(f"rm -rf {SHOTS} && mkdir -p {SHOTS} && grim -o {rig.output} -t ppm {SHOTS}/reference.ppm")
    width = int(rig.sh(f"head -c 64 {SHOTS}/reference.ppm | tr -s ' \\n' ' ' | cut -d' ' -f2"))
    rect = shot_rect(output, window, width / output["size"][0])
    printed = rig.sh(
        f"python3 - {rig.output} {SHOTS}/reference.ppm {' '.join(map(str, rect))} "
        f"--seconds {RECORD_SECONDS} --recordings {RECORDINGS} --pool {POOL}",
        stdin=(RIG.parent / "screencopy.py").read_text(), timeout=RECORD_SECONDS * RECORDINGS + 60)
    ended = rig.output_info()
    rig.sh(f"rm -rf {SHOTS}")
    frames = [json.loads(line) for line in printed.splitlines() if line.startswith("{")]
    recordings = []
    for number in range(RECORDINGS):
        mine = [f for f in frames if f["rec"] == number]
        bad = [f for f in mine if f.get("failed") or f.get("stalled") or f["marker"] > 0
               or f["mismatch"] > MISMATCH * f["samples"]]
        recordings.append({"frames": len(mine), "buffers": sorted({f["buf"] for f in mine}),
                           "first": mine[0] if mine else None, "bad": len(bad), "first_bad": bad[:6]})
    view = [[o["camera"], o["zoom"]] for o in (output, ended)]
    record = {"output": rig.output, "rect": rect, "view": view, "recordings": recordings}
    (rig.artifacts / "hw-share.json").write_text(json.dumps(record, indent=1))
    why = json.dumps(record)

    assert view[0] == view[1], f"the view moved during the share: {why}"
    for number, seen in enumerate(recordings):
        assert seen["frames"] >= FRAMES, f"recording {number + 1} has too few frames: {why}"
        assert seen["buffers"] == list(range(POOL)), f"recording {number + 1} missed a buffer: {why}"
        assert seen["bad"] == 0, f"recording {number + 1} has frames that are not whole: {why}"

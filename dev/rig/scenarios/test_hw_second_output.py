"""A camera move on the second output while the pointer rests on the
first: it animates there frame by frame, a frame is drawn at its target,
and the first output's view stays put. With no input device the move
starts through IPC: the pointer is sent to the second output, the move
asked for, and the pointer sent back, all within a fraction of a second of
the move's start.

A snapshot follows each drawn frame, but none when the view moved less
than half a pixel from the one the state file last took, which a landing
sometimes is. So a move whose last snapshot is short of the target by
less than that says nothing, and the move runs again, up to ATTEMPTS
times: a compositor that never draws the landing ends every one short."""

import json

import pytest

pytestmark = pytest.mark.hw

DISTANCE = (8000, -3000)
# Distinct views the second output must draw on the way: an animation, not
# a jump.
FRAMES = 5
# The three msg calls that start the move finish well inside this: frames
# drawn later are drawn with the pointer back on the first output.
STARTED = 0.2
TRACE_SECONDS = 3
ATTEMPTS = 4


def camera(state, name):
    return next(tuple(o["camera"]) for o in state["outputs"] if o["name"] == name)


def move(rig, first, second, there, back, target):
    trace = rig.trace(TRACE_SECONDS, launch=(
        f"driftwm msg action send-cursor-to-output {there} && "
        f"driftwm msg camera -- {target[0]:g} {target[1]:g} && "
        f"driftwm msg action send-cursor-to-output {back}"))
    (launched,) = [r["t"] for r in trace if "launched" in r]
    views = [(t - launched, camera(s, second), camera(s, first)) for t, s in trace.states()]
    drawn = [v for _, v, _ in views]
    start = drawn[0]
    return {
        "target": target,
        "frames": sum(1 for i in range(1, len(drawn)) if drawn[i] != drawn[i - 1]),
        "frames_after_pointer_back": len({v for t, v, _ in views if t >= STARTED and v != start}),
        "last": drawn[-1],
        "landed_s": next((round(t, 3) for t, v, _ in views if v == target), None),
        "first_views": sorted({w for _, _, w in views}),
    }


def test_a_camera_move_on_the_second_output_animates_and_lands_while_the_pointer_rests_on_the_first(rig):
    outputs = [o["name"] for o in rig.state()["outputs"]]
    if len(outputs) < 2:
        pytest.skip("one output: plug a second display in before the run starts")
    first, second = outputs[:2]
    home = rig.cursor()["output"]
    moves = []
    try:
        rig.cursor_to(first)
        there = rig.cursor_to(second)
        back = rig.cursor_to(first)
        resting = rig.cursor()
        state = rig.state()
        start, still = camera(state, second), camera(state, first)
        for attempt in range(ATTEMPTS):
            target = (start[0] + DISTANCE[0], start[1] + DISTANCE[1]) if attempt % 2 == 0 else start
            moves.append(move(rig, first, second, there, back, target))
            if moves[-1]["last"] == target:
                break
        after = rig.cursor()
    finally:
        for name in outputs:
            rig.cursor_to(name)
            rig.msg("camera", "--", 0, 0)
        rig.cursor_to(home)
    record = {"first": first, "second": second, "start": start, "moves": moves,
              "pointer": [resting, after]}
    (rig.artifacts / "hw-second-output.json").write_text(json.dumps(record, indent=1))
    why = json.dumps(record)

    assert (after["output"], after["x"], after["y"]) == (
        resting["output"], resting["x"], resting["y"]), f"the pointer did not rest on {first}: {why}"
    for m in moves:
        assert m["frames"] >= FRAMES, f"{second} drew too few views on the way: {why}"
        assert m["frames_after_pointer_back"] >= FRAMES - 2, (
            f"{second} stopped animating once the pointer left: {why}")
        assert m["last"] == pytest.approx(m["target"], abs=0.5), f"{second} stopped short: {why}"
        assert m["first_views"] == [still], f"{first}'s view moved: {why}"
    assert moves[-1]["last"] == moves[-1]["target"], (
        f"no frame drawn at the target in {ATTEMPTS} moves on {second}: {why}")

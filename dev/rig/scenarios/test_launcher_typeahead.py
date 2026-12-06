"""Keys typed the moment a launcher opens: a layer surface that asks for the
keyboard exclusively gets it at its first commit, so a fast type-ahead
reaches the launcher before it has drawn, not the window that had focus."""

import json

import pytest
from conftest import WaitTimeout

pytestmark = pytest.mark.vm_only("the keys are typed with injected input")

TYPED = "qzxj"
CODES = [16, 44, 45, 36]
LOG = "/tmp/rig-launcher.jsonl"
TYPED_INTO = "/tmp/rig-typed.txt"
# Long enough for the keys to go down after the launcher's first commit and
# before its first buffer, through an ssh round trip or two.
DRAW_AFTER_MS = 1000


def test_keys_typed_after_a_launchers_first_commit_reach_it_before_it_has_drawn(rig):
    rig.sh(f"setsid -f foot --app-id rig-typing sh -c 'stty raw -echo; exec cat > {TYPED_INTO}' "
           ">/dev/null 2>&1")
    foot = rig.wait_window(app_id="rig-typing")
    rig.wait_for(lambda: rig.window(foot["id"])["is_focused"], "the terminal focused",
                 error=WaitTimeout)
    # The input tool's devices take a while to appear the first time.
    rig.inp(f"goto-window {foot['id']}")

    rig.sh(f"setsid -f python3 /mnt/rig/launcher.py --draw-after {DRAW_AFTER_MS} --seconds 1 "
           f"> {LOG} 2>&1")
    rig.wait_for(lambda: "first_commit" in rig.sh(f"cat {LOG}"), "the launcher's first commit",
                 error=WaitTimeout)
    typed = rig.inp(" , ".join(f"key {c}" for c in TYPED))
    rig.wait_for(lambda: rig.sh("pgrep -f '[l]auncher.py' || echo gone").strip() == "gone",
                 "the launcher to exit", error=WaitTimeout)

    records = [json.loads(line) for line in rig.sh(f"cat {LOG}").splitlines()
               if line.startswith("{")]
    drawn = next(r["t"] for r in records if r.get("step") == "first_buffer")
    if float(typed[-1].split()[0]) / 1000 >= drawn:
        raise WaitTimeout("the keys went down after the launcher drew: nothing to judge")
    reached = [r["key"] for r in records if r.get("pressed")]
    assert rig.sh(f"cat {TYPED_INTO}") == "", "keys landed in the terminal"
    assert reached == CODES

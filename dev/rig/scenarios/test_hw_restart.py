import re

import pytest
from conftest import MODE_LINE
from pixels import off_dominant

pytestmark = pytest.mark.hw

BETWEEN = re.compile(r"foreground VT between the runs: (\S+) \(the run started from (\S+)\)")
# Past restart's own worst case: a stop that escalates (45 s), clearing the
# saved state (30 s), the start (90 s) and the wait for an answer (30 s).
RESTART_SECONDS = 240


@pytest.mark.seconds(RESTART_SECONDS + 60)
def test_a_stop_and_start_in_one_run_returns_to_the_start_vt_between_and_renders_after(rig):
    restart = rig.run("restart", timeout=RESTART_SECONDS, check=False)
    printed = restart.stdout + restart.stderr
    between = BETWEEN.search(printed)
    assert between, f"restart printed no foreground VT line:\n{printed}"
    assert between[1] == between[2], printed
    assert restart.returncode == 0, printed
    status = rig.run("status", check=False)
    rig.wait_outputs(rig.output_count)
    lines = rig.logs()
    image = rig.grab("restart-after")

    rig.assert_log_clean(rig.log_start)
    assert status.returncode == 0, f"the second run is not up and in front:\n{status.stdout}"
    modes = {m[1] for m in map(MODE_LINE.search, lines) if m}
    assert [o["name"] for o in rig.state()["outputs"] if o["name"] not in modes] == []
    assert off_dominant(image, enough=100) >= 100, "the frame after the second start is blank"

import pytest
from conftest import MODE_LINE, denied

pytestmark = pytest.mark.hw


def test_the_run_starts_on_real_kms_with_a_mode_per_output_and_a_clean_log(rig):
    status = rig.run("status", check=False)
    # The start the session found, kept before any scenario: pytest runs
    # test_hw_restart first, and that replaces the run's log.
    lines = rig.first_start
    outputs = rig.start_outputs

    # Ready is the unit's notify; status is only clean while it is active.
    assert status.returncode == 0, f"the run is not up and in front:\n{status.stdout}{status.stderr}"
    assert [line for line in lines if denied(line)] == []
    modes = {m[1]: m[0] for m in map(MODE_LINE.search, lines) if m}
    assert modes, "no 'Output NAME: mode WxH@NHz' line at start"
    assert [o["name"] for o in outputs if o["name"] not in modes] == [], f"mode lines: {modes}"
    assert all(o["size"][0] > 0 and o["size"][1] > 0 for o in outputs), outputs

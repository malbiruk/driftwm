"""Caps Lock and Num Lock pressed on a real keyboard flip `caps_lock` and
`num_lock` in `msg state`, and a second press flips them back."""

import pytest

pytestmark = pytest.mark.vm_only("the keys are written to the guest's keyboard")

KEY_CAPSLOCK, KEY_NUMLOCK = 58, 69
KEYBOARD = "AT Translated Set 2 keyboard"
# The input tool's keyboard has neither lock key, so the press goes to the
# guest's own PS/2 keyboard, which libinput reads like any other: an event
# written to an evdev node is delivered to every reader of the device.
PRESS = f"""
import glob, struct, sys, time
if open("/sys/class/dmi/id/product_name").read().strip() != "driftwm-rig":
    sys.exit("not the rig guest")
node = next(p for p in glob.glob("/sys/class/input/event*")
            if open(p + "/device/name").read().strip() == "{KEYBOARD}")
with open("/dev/input/" + node.rsplit("/", 1)[1], "wb", buffering=0) as device:
    for value in (1, 0):
        now = time.time()
        sec, usec = int(now), int(now % 1 * 1e6)
        device.write(struct.pack("qqHHi", sec, usec, 1, int(sys.argv[1]), value)
                     + struct.pack("qqHHi", sec, usec, 0, 0, 0))
        time.sleep(0.03)
"""


def press(rig, code):
    rig.run("sh", "--root", f"python3 - {code}", stdin=PRESS)


@pytest.mark.parametrize("key, code", [("caps_lock", KEY_CAPSLOCK), ("num_lock", KEY_NUMLOCK)])
def test_a_lock_key_flips_its_state_and_a_second_press_flips_it_back(rig, key, code):
    before = rig.state()[key]

    press(rig, code)
    flipped = rig.wait_for(lambda: rig.state()[key] != before, f"{key} flipped", timeout=5)
    press(rig, code)
    back = rig.wait_for(lambda: rig.state()[key] == before, f"{key} back", timeout=5)

    assert flipped and back

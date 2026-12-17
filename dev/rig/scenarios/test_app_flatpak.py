"""A Flatpak, started the ways a user starts one. Its sandbox refuses to start
with a capability it did not ask for, and how a session begins decides whether
all it starts has one. So driftwm comes from a login on the console, and from
driftwm-session."""

import pytest
import realapps
from conftest import APPS_DISK

APP = "org.xfce.mousepad"
COMMAND = f"flatpak run {APP}"
KEY_NAMES = {" ": "space", ".": "dot"}
# As if installed in the guest: the disk has Fedora's own packages of flatpak.
INSTALL = f"""set -e
command -v flatpak >/dev/null || rpm -i {APPS_DISK}/opt/flatpak/rpms/*.rpm
mountpoint -q /var/lib/flatpak || mount --bind {APPS_DISK}/opt/flatpak/system /var/lib/flatpak
"""

pytestmark = [*realapps.MARKS, pytest.mark.usefixtures("flatpak"),
              pytest.mark.config({"keybindings": {
                  "mod+shift+f": f"spawn {COMMAND}",
                  "mod+shift+t": "spawn foot --app-id rig-terminal"}})]


@pytest.fixture
def flatpak(rig_vm, apps_disk):
    rig_vm.run("sh", "--root", INSTALL)
    # Mousepad asks about text an earlier scenario left unsaved.
    rig_vm.sh(f"flatpak kill {APP} 2>/dev/null; rm -rf ~/.var/app/{APP}")


def press(rig, letter):
    rig.inp(f"key-down leftmeta , key-down leftshift , key {letter} , key-up leftshift , "
            "key-up leftmeta")


def from_a_binding(rig):
    press(rig, "f")


def from_a_terminal(rig):
    press(rig, "t")
    terminal = rig.wait_window(app_id="rig-terminal")
    rig.inp(f"goto-window {terminal['id']} , click left")
    realapps.type_text(rig, [KEY_NAMES.get(c, c) for c in COMMAND] + ["enter"])


@pytest.mark.parametrize("start", [from_a_binding, from_a_terminal])
@pytest.mark.parametrize("login", [
    pytest.param("console", marks=pytest.mark.session_mode("tty")),
    pytest.param("driftwm-session", marks=pytest.mark.session_mode("login")),
])
def test_a_flatpak_opens_and_takes_text(rig, login, start):
    start(rig)

    rig.wait_for(lambda: [w for w in rig.windows() if w["app_id"] == APP], "the Flatpak's window",
                 40)
    wid = rig.wait_window(app_id=APP)["id"]
    rig.inp(f"goto-window {wid} , click left")
    realapps.type_text(rig, "rig")
    # Mousepad marks a document with unsaved text.
    rig.wait_for(lambda: (w := rig.window(wid)) and w["title"].startswith("*"),
                 "the typed text in the Flatpak")

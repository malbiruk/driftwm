"""Stand-ins with a relaunch command: the grey line under the name, a click
on it relaunching into the command in the stand-in's place, and the
`msg relaunch-command` edits and refusals."""

from apps import ppm, screen_rect

MARKER = "/tmp/rig-relaunched"
COMMAND = ["kitty", "sh", "-c", f"echo relaunched > {MARKER}; exec sleep 1000"]


def text_rows(rig, window, name):
    """The runs of screen rows inside a stand-in's body that carry text,
    as (first, last) pairs, with the cursor parked off the window."""
    rig.inp("goto 5 5")
    left, top, right, bottom = screen_rect(rig, rig.settle(lambda: rig.window(window["id"])))
    _, _, rows = ppm(rig.shot(name))
    background = rows[bottom - 10][(left + 10) * 3:(left + 11) * 3]
    runs = []
    for y in range(top + 30, bottom - 5):
        row = rows[y][(left + 20) * 3:(right - 20) * 3]
        if any(row[i:i + 3] != background for i in range(0, len(row), 3)):
            if runs and runs[-1][1] == y - 1:
                runs[-1][1] = y
            else:
                runs.append([y, y])
    return [tuple(r) for r in runs]


def kitty_stand_in(rig, *command_args):
    rig.need("kitty")
    rig.sh(f"rm -f {MARKER}; setsid -f kitty >/dev/null 2>&1")
    window = rig.wait_window(app_id="kitty", timeout=30)
    if command_args:
        rig.msg("relaunch-command", "--id", window["id"], *command_args)
    rig.msg("suspend", "--id", window["id"])
    rig.wait_for(lambda: rig.window(window["id"])["suspended"], "the stand-in")
    rig.msg("focus", "--id", window["id"])
    return window


def test_a_click_on_the_relaunch_line_relaunches_into_the_command_in_place(rig):
    window = kitty_stand_in(rig, "--label", "notes", "--", *COMMAND)
    name, line = text_rows(rig, window, "stand-in-line.ppm")

    rig.inp(f"goto 960 {(line[0] + line[1]) // 2} , click left")

    rig.wait_for(lambda: "pid" in rig.window(window["id"]), "the relaunch", timeout=30)
    relaunched = rig.settle(lambda: rig.window(window["id"]))
    assert (relaunched["position"], relaunched["size"]) == (window["position"], window["size"])
    assert rig.wait_for(lambda: rig.sh(f"cat {MARKER} 2>/dev/null || true").strip(),
                        "the command's marker") == "relaunched"
    assert name[1] < line[0], "the line is not under the name"


def test_the_relaunch_line_follows_msg_edits_on_the_stand_in(rig):
    window = kitty_stand_in(rig)
    alone = text_rows(rig, window, "stand-in-alone.ppm")

    rig.msg("relaunch-command", "--id", window["id"], "--", "kitty", "htop")
    with_line = text_rows(rig, window, "stand-in-command.ppm")
    got = rig.run("msg", "relaunch-command", "--id", str(window["id"])).stdout.strip()
    rig.msg("relaunch-command", "--id", window["id"], "--clear")
    cleared = text_rows(rig, window, "stand-in-cleared.ppm")

    assert len(alone) == 1 and len(with_line) == 2
    assert got == "kitty htop"
    # The name and the line are centred as one block, so the name rises.
    assert with_line[0][0] < alone[0][0]
    assert cleared == alone


def test_relaunch_command_refuses_an_empty_command_a_bare_label_and_a_guess(rig):
    window = rig.client("rig-one")

    empty = rig.run("msg", "relaunch-command", "--id", str(window["id"]), "--", "",
                    check=False)
    label = rig.run("msg", "relaunch-command", "--id", str(window["id"]), "--label", "x",
                    check=False)

    assert empty.returncode != 0 and "relaunch command is empty" in empty.stderr
    # The CLI refuses a label without a command before sending anything.
    assert label.returncode != 0


def test_from_inside_a_process_with_two_windows_it_asks_for_an_id(rig):
    rig.need("footclient")
    out = "/tmp/rig-guess.out"
    rig.sh(f"rm -f {out}; setsid -f foot --server >/dev/null 2>&1; sleep 0.5; "
           "setsid -f footclient --app-id rig-shared-a >/dev/null 2>&1")
    rig.wait_window(app_id="rig-shared-a")
    rig.sh("setsid -f footclient --app-id rig-shared-b sh -c "
           f"'driftwm msg relaunch-command -- kitty htop > {out} 2>&1; exec sleep 1000' "
           ">/dev/null 2>&1")
    rig.wait_window(app_id="rig-shared-b")

    reply = rig.wait_for(lambda: rig.sh(f"cat {out} 2>/dev/null || true").strip(), "the reply")
    assert "owns 2 windows; pick one with --id" in reply

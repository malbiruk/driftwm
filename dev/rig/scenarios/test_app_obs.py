"""Recordings as their viewer gets them: OBS through the screen-cast portal,
in dmabufs, and wf-recorder with sound. Both read back frame by frame."""

import json

import pytest
import realapps
from apps import screen_rect
from conftest import WaitTimeout
from realapps import shared_buffers  # noqa: F401

pytestmark = realapps.VM_ONLY

# A session bus of its own with PipeWire and the portal, then "$@" on it: the
# guest's bus starts the guest's services, not those of the apps' disk.
SESSION = r"""#!/bin/bash
export XDG_CURRENT_DESKTOP=driftwm PIPEWIRE_RUNTIME_DIR=$HOME/run PULSE_RUNTIME_PATH=$HOME/run/pulse
mkdir -p "$PULSE_RUNTIME_PATH"
dbus-update-activation-environment --all
until_up() {
    for _ in {1..200}; do "$@" >/dev/null 2>&1 && return; sleep 0.1; done
    echo "session: no answer to: $*"
    exit 1
}
pipewire >pipewire.log 2>&1 &
until_up test -S "$PIPEWIRE_RUNTIME_DIR/pipewire-0"
wireplumber >wireplumber.log 2>&1 &
pipewire-pulse >pulse.log 2>&1 &
until_up pactl info
pactl load-module module-null-sink sink_name=rig
pactl set-default-sink rig
pactl set-default-source rig.monitor
/usr/lib/xdg-desktop-portal-wlr -l TRACE -c "$HOME/xdpw.conf" >xdpw.log 2>&1 &
until_up gdbus call --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.DBus.Properties.Get org.freedesktop.portal.ScreenCast version
exec "$@"
"""
PORTALS = "[preferred]\norg.freedesktop.impl.portal.ScreenCast=wlr\n"
XDPW = "[screencast]\nchooser_type=none\noutput_name={}\n"
USER = """[General]
FirstRun=true
ConfirmOnExit=false
[Basic]
Profile=rig
ProfileDir=rig
SceneCollection=rig
SceneCollectionFile=rig
"""
PROFILE = """[General]
Name=rig
[Output]
Mode=Simple
[SimpleOutput]
FilePath={home}
RecFormat2=mkv
RecQuality=HQ
RecEncoder=x264
[Video]
BaseCX={width}
BaseCY={height}
OutputCX={width}
OutputCY={height}
FPSCommon=30
"""
SCENE = json.dumps({
    "name": "rig", "current_scene": "Scene", "current_program_scene": "Scene",
    "scene_order": [{"name": "Scene"}],
    "sources": [
        {"id": "pipewire-screen-capture-source", "versioned_id": "pipewire-screen-capture-source",
         "name": "Screen", "settings": {"ShowCursor": False}},
        {"id": "scene", "versioned_id": "scene", "name": "Scene",
         "settings": {"id_counter": 1, "items": [{"name": "Screen", "id": 1, "visible": True}]}},
    ],
})
OBS = "com.obsproject.Studio"
DMABUF = r"selected buffertype 3"
OLD, NEW = (0xc0, 0, 0), (0, 0xa0, 0)


class Obs:
    def __init__(self, rig):
        self.rig = rig
        output = rig.state()["outputs"][0]
        width, height = output["size"]
        self.app = realapps.App(rig, "obs")
        self.xdpw = f"{self.app.home}/xdpw.log"
        files = {
            "session": SESSION,
            "xdpw.conf": XDPW.format(output["name"]),
            ".config/xdg-desktop-portal/driftwm-portals.conf": PORTALS,
            ".config/obs-studio/user.ini": USER,
            ".config/obs-studio/basic/profiles/rig/basic.ini":
                PROFILE.format(home=self.app.home, width=width, height=height),
            ".config/obs-studio/basic/scenes/rig.json": SCENE,
        }
        for path, text in files.items():
            rig.put(f"{self.app.home}/{path}", text)

    def start(self, *args):
        self.app.start("dbus-run-session", "--", "bash", "./session", "obs", "--disable-updater",
                       "--disable-shutdown-check", "--disable-missing-files-check",
                       "--collection", "rig", "--profile", "rig", "--scene", "Scene", *args)

    def wait_frames(self, count):
        """Until driftwm has filled `count` more capture buffers."""

        def frames():
            return int(self.rig.sh(f"grep -c 'ready event' {self.xdpw} || true").strip() or 0)

        before = frames()
        self.rig.wait_for(lambda: frames() >= before + count, f"{count} captured frames", 30,
                          error=WaitTimeout)

    def stop(self):
        """End the recording the way a user's quit does; returns its path."""
        self.rig.sh("pkill -INT -x obs")
        self.rig.wait_for(lambda: not self.rig.sh("pgrep -x obs || true").strip(), "OBS gone", 20,
                          error=WaitTimeout)
        return self.rig.sh(f"ls {self.app.home}/*.mkv").strip()


def pixel_over_time(rig, app, video, x, y):
    """The video's colour around one point, frame by frame."""
    raw = rig.sh_bytes(f"env HOME={app.home} rig-app ffmpeg -v error -i '{video}' "
                       f"-vf crop=8:8:{x - 4}:{y - 4},scale=1:1 -f rawvideo -pix_fmt rgb24 -")
    return [tuple(raw[i:i + 3]) for i in range(0, len(raw), 3)]


def near(colour, wanted):
    return all(abs(a - b) < 40 for a, b in zip(colour, wanted, strict=True))


@pytest.mark.usefixtures("shared_buffers")
@pytest.mark.config({"window_rules": [
    # Out of view and never navigated to: a view that moves repaints every
    # buffer, which would hide a stale one.
    {"app_id": OBS, "widget": True, "position": [6000, 0]},
]})
def test_a_recording_shows_every_window_as_it_is_now(rig):
    obs = Obs(rig)
    flag, colour = f"{obs.app.home}/recolour", r"\033]11;#{:02x}{:02x}{:02x}\007"
    rig.spawn(["foot", "--app-id", "rig-still", "--window-size-pixels=500x400", "sh", "-c",
               f"printf '{colour.format(*OLD)}'; until [ -e {flag} ]; do sleep 0.05; done; "
               f"printf '{colour.format(*NEW)}'; sleep 600"])
    still = rig.wait_window(app_id="rig-still")
    # Something small that keeps changing, so frames keep coming.
    rig.spawn(["foot", "--app-id", "rig-ticker", "--window-size-pixels=200x100", "sh", "-c",
               "while sleep 0.05; do date +%N; done"])
    ticker = rig.wait_window(app_id="rig-ticker")
    rig.msg("move", "--id", still["id"], "--", -300, 0)
    rig.msg("move", "--id", ticker["id"], "--", 300, 0)
    rig.msg("camera", "--", 0, 0)
    camera = rig.settle(rig.camera)
    left, top, right, bottom = screen_rect(rig, rig.settle(lambda: rig.window(still["id"])))

    obs.start("--startrecording")
    obs.app.wait_line("Recording Start", "the recording", 40, error=WaitTimeout)
    obs.wait_frames(30)
    if not rig.sh(f"grep -E '{DMABUF}' {obs.xdpw} || true"):
        pytest.fail("setup: the portal does not capture into dmabufs, the buffers this "
                    "scenario is about")
    rig.sh(f"touch {flag}")
    obs.wait_frames(30)
    assert rig.camera() == camera, "setup: the view moved, which repaints every buffer"
    video = obs.stop()

    seen = pixel_over_time(rig, obs.app, video, (left + right) // 2, (top + bottom) // 2)
    first = next((i for i, c in enumerate(seen) if near(c, OLD)), len(seen))
    turned = next((i for i, c in enumerate(seen) if near(c, NEW)), len(seen))
    if not first < turned < len(seen):
        pytest.fail(f"setup: the recording misses the window or its new colour: {seen[::10]}")
    wrong = [i for i, c in enumerate(seen[first:], first)
             if not near(c, OLD if i < turned else NEW)]
    assert wrong == [], f"{len(wrong)} of {len(seen) - first} frames do not show the window as " \
        f"it was, first {seen[wrong[0]]} in frame {wrong[0]}"
    obs.app.assert_no_protocol_error()


def test_a_recording_with_sound_starts_both_together(rig):
    """wf-recorder lines its streams up by the clock each frame is stamped
    with, so a frame stamped on another clock than the sound's is dropped or
    lands far from it."""
    rig.spawn(["foot", "--app-id", "rig-ticker", "sh", "-c", "while sleep 0.05; do date +%N; done"])
    rig.wait_window(app_id="rig-ticker")
    app = realapps.App(rig, "wf-recorder", {
        "session": SESSION, "xdpw.conf": "",
        ".config/xdg-desktop-portal/driftwm-portals.conf": PORTALS})
    app.start("dbus-run-session", "--", "bash", "./session", "wf-recorder", "--audio",
              "--file", "out.mkv")
    rig.wait_for(lambda: len(app.lines(r"frame_v1#[0-9]+\.ready\(")) >= 60, "60 captured frames",
                 40, error=WaitTimeout)
    rig.sh("pkill -INT -x wf-recorder")
    rig.wait_for(lambda: not rig.sh("pgrep -x wf-recorder || true").strip(), "wf-recorder gone",
                 error=WaitTimeout)

    packets = json.loads(app.run("ffprobe", "-v", "error", "-of", "json", "-show_entries",
                                 "stream=codec_type:packet=codec_type,pts_time",
                                 f"{app.home}/out.mkv"))["packets"]
    starts = {kind: min((float(p["pts_time"]) for p in packets if p["codec_type"] == kind),
                        default=None) for kind in ("video", "audio")}
    if starts["audio"] is None:
        pytest.fail("setup: the recording has no sound")
    assert starts["video"] is not None, "every picture was dropped"
    assert abs(starts["video"] - starts["audio"]) < 0.5, starts
    app.assert_no_protocol_error()


def test_the_smoke_round_of_obs(rig):
    obs = Obs(rig)
    obs.start()
    wid = rig.wait_window(app_id=OBS, timeout=40)["id"]

    realapps.smoke(rig, wid, realapps.type_into(obs.app, wid))
    obs.app.assert_no_protocol_error()

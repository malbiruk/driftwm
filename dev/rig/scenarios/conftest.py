"""Fixtures for the rig scenarios.

The scenarios run on the host and reach driftwm only through `dev/rig/rig`,
which runs everything inside the rig VM: nothing here starts a compositor,
a client or an input device locally. With no rig VM up every scenario
skips, so a bare `pytest` is harmless. dev/docs/rig.md has the how-to.

With --hw they reach the real-hardware target instead, `dev/rig/rig --hw`:
one compositor for the whole run on a spare virtual terminal, a config
reload between scenarios, no injected input, and a deny-list over the
compositor's log for every scenario. Scenarios marked `hw` run only there,
and those marked `vm_only` only in the VM.
"""

import collections
import copy
import json
import os
import re
import select
import shlex
import signal
import subprocess
import time
from pathlib import Path

import pytest
from pixels import read_ppm

pytest.register_assert_rewrite("realapps")

RIG = Path(__file__).resolve().parent.parent / "rig"
REPO = RIG.parent.parent.parent
SCENARIO_SECONDS = 180
HEADS_MAX = 2
CONFIG = "~/.config/driftwm/config.toml"
APPS_DISK = "/opt/rig-apps"
HOMES = "/tmp/rig-apps"  # where realapps.py runs its apps
RENDER_NODE = "/dev/dri/renderD128"
VKMS_CARD = "/dev/dri/rig-vkms"
VIRTUAL_GPU = {"backend": {"render_gpu": VKMS_CARD, "gpus": "render"}}
# The least that makes a display for the kernel's virtual display driver.
VKMS = f"""set -e
modprobe vkms create_default_dev=0
cd /sys/kernel/config/vkms
if [ ! -d rig ]; then
    mkdir rig rig/planes/p rig/crtcs/c rig/encoders/e rig/connectors/o
    echo 1 >rig/planes/p/type
    ln -s $PWD/rig/crtcs/c rig/planes/p/possible_crtcs/
    ln -s $PWD/rig/crtcs/c rig/encoders/e/possible_crtcs/
    ln -s $PWD/rig/encoders/e rig/connectors/o/possible_encoders/
fi
echo 1 >rig/enabled
udevadm settle
ln -sfn $(basename /sys/devices/faux/rig/drm/card*) {VKMS_CARD}
"""
# Undoes what `shared_buffers` and `virtual_gpu` change, if anything.
DEVICES_BACK = f"""set -e
if [ -e {RENDER_NODE}.real ]; then mv -f {RENDER_NODE}.real {RENDER_NODE}; fi
if [ -e {VKMS_CARD} ]; then
    # Not from under a running compositor.
    systemctl stop rig-direct.service
    echo 0 >/sys/kernel/config/vkms/rig/enabled
    rm {VKMS_CARD}
fi
"""
NO_INPUT = ("no injected input on real hardware: an injected device reaches "
            "whichever session is on screen")
NO_HEADS = "no virtual heads on real hardware: the displays are the machine's own"
NO_LOGIN = "only the direct mode on real hardware: a run is one direct session"
NO_RELOGIN = "no relogin on real hardware: a run is one direct session"

# Momentum off: a mouse pan otherwise coasts after release, and "exactly
# the drag" would depend on timing. Xwayland only where a scenario asks for
# it: xwayland-satellite panics on a broken pipe whenever the compositor
# stops, which a scenario that checks the journal for panics would count.
BASE_CONFIG = {
    "autostart": [],
    "navigation": {"drift": 0},
    "xwayland": {"enabled": False},
    "input": {
        "trackpad": {"tap_to_click": False, "disable_while_typing": False},
        # input.py names each output's touchscreen after the output.
        "touch": {"devices": [{"name": f"driftwm-rig-touch-Virtual-{i}",
                               "map_to_output": f"Virtual-{i}"} for i in (1, 2)]},
    },
}
# Real hardware has neither the VM's virtual devices nor anything to set up
# for them, and an X11 helper would outlive the scenarios that never use it.
BASE_CONFIG_HW = {
    "autostart": [],
    "navigation": {"drift": 0},
    "xwayland": {"enabled": False},
}

# foot's section for colours, new name first: foot renamed it and later
# dropped the old name, and a section it does not know is an error line in
# its window, with the default colours kept.
FOOT_SECTIONS = ("colors-dark", "colors")

# ERROR and WARN lines that mean a failed frame, modeset or shader.
DENY = (
    "Failed to queue frame",
    "Render frame error",
    "DRM error",
    "frame_submitted error",
    "Failed to activate DRM",
    "Failed to reset DRM surface state",
    "FAILED: drm.create_surface",
    "DrmCompositor failed",
    "Mode change rejected by kernel",
    "Failed to compile shader",
    "Failed to read shader",
    "Failed to recreate DRM surface",
    "rejected by kernel",
    "get_connector failed",
    "could not resolve intent",
    "render fence on",
    "Failed to compile",
    "shader compilation failed",
    "Failed to upload texture",
    "Failed to load image",
    "shader-bake",
    "dmabuf render failed",
    "offscreen render failed",
    "map_texture failed",
    "SHM buffer copy failed",
    "dmabuf sync wait failed",
    # An output that never lights is absent from `state`: only this says so.
    "has no available CRTC",
)
LEVEL = re.compile(r"^\S+\s+(ERROR|WARN)\b")
RELOADED = "Config reloaded"
# `state` carries no mode; the backend logs one line per output it lights.
MODE_LINE = re.compile(r"Output (\S+): mode (\d+)x(\d+)@(\d+)Hz")


def denied(line):
    """A log line the hardware scenarios fail on: a deny-listed ERROR or WARN,
    an error the GL driver reported, or a panic at any level (it goes to
    stderr, outside the log format)."""
    if "panicked at" in line:
        return True
    level = LEVEL.match(line)
    # smithay passes the driver's own error reports on as ERROR lines
    # starting "[GL]"; its deprecation notes come as WARN.
    return bool(level) and (any(s in line for s in DENY)
                            or (level[1] == "ERROR" and "[GL]" in line))


def alacritty(app_id, background, *command):
    """argv for an alacritty window, a client that draws with GL."""
    return ["alacritty", "--class", app_id, "-o", f'colors.primary.background="#{background}"',
            "-e", *(command or ("sleep", "600"))]


def foot(app_id, background, *command):
    """argv for a foot window, a client that draws into shared memory."""
    return ["foot", "--app-id", app_id, "-o", Rig.current.foot_background(background),
            *(command or ("sleep", "600"))]


def kitty(app_id, background, *command):
    """argv for a kitty window, a GL client that hides a resting pointer itself,
    half a second after it last entered or moved.
    confirm_os_window_close=0: a window that runs a command counts as busy.
    kitty reopens at the size of the last window it closed, fullscreen too, so
    remember_window_size=no and a cache directory of its own; it sits under the
    session user's runtime directory, as kitty fails on one another user made."""
    return ["sh", "-c", 'KITTY_CACHE_DIRECTORY="$XDG_RUNTIME_DIR/rig-kitty" exec kitty "$@"',
            "kitty", "--config", "NONE", "--class", app_id, "-o", f"background=#{background}",
            "-o", "mouse_hide_wait=0.5", "-o", "confirm_os_window_close=0",
            "-o", "remember_window_size=no", *(command or ("sleep", "600"))]


def merge(base, override):
    """Deep-merge `override` into a copy of `base`; a None value deletes."""
    out = copy.deepcopy(base)
    for key, value in override.items():
        if value is None:
            out.pop(key, None)
        elif isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = merge(out[key], value)
        else:
            out[key] = copy.deepcopy(value)
    return out


def to_toml(config):
    """Write a config dict as TOML: one header per table, so overrides can
    never produce the duplicate tables that concatenated text would."""

    def key(k):
        return k if re.fullmatch(r"[A-Za-z0-9_-]+", k) else json.dumps(k)

    def value(v):
        if isinstance(v, bool):
            return "true" if v else "false"
        if isinstance(v, (int, float)):
            return repr(v)
        if isinstance(v, str):
            return json.dumps(v)
        if isinstance(v, list):
            return "[" + ", ".join(value(x) for x in v) + "]"
        raise TypeError(f"no TOML for {v!r}")

    def is_table_array(v):
        return isinstance(v, list) and v and all(isinstance(x, dict) for x in v)

    lines = []

    def table(path, d, header):
        scalars = [(k, v) for k, v in d.items() if not isinstance(v, dict) and not is_table_array(v)]
        if header and (scalars or not d or header.startswith("[[")):
            lines.append("")
            lines.append(header)
        lines.extend(f"{key(k)} = {value(v)}" for k, v in scalars)
        for k, v in d.items():
            sub = [*path, key(k)]
            if isinstance(v, dict):
                table(sub, v, f"[{'.'.join(sub)}]")
            elif is_table_array(v):
                for item in v:
                    table(sub, item, f"[[{'.'.join(sub)}]]")

    table([], config, None)
    return "\n".join(lines).lstrip("\n") + "\n"


class ScenarioTimeout(Exception):
    pass


class WaitTimeout(RuntimeError):
    """A plumbing wait ran out. Not an AssertionError, so a strict xfail on a
    bug assertion cannot take it for the bug."""


class Rig:
    """The running rig VM, or with `hw` the real-hardware run, as one test
    session sees it."""

    # The test session's rig, for the argv helpers above, which are given none.
    current = None

    def __init__(self, artifacts, hw=False):
        self.artifacts = artifacts
        self.hw = hw
        self.target = ["--hw"] if hw else []
        self._serve = None
        self._grabs = 0
        self._installed = {}
        self.foot_section = None
        self.recent_shots = collections.deque(maxlen=3)

    def run(self, *args, stdin=None, timeout=60, check=True, text=True):
        out = subprocess.run([str(RIG), *self.target, *args], input=stdin, capture_output=True,
                             text=text, timeout=timeout,
                             env={**os.environ, "RIG_ARTIFACTS": str(self.artifacts)})
        if check and out.returncode != 0:
            raise RuntimeError(f"rig {shlex.join([*self.target, *args])} exited {out.returncode}:\n"
                               f"{out.stdout}{out.stderr}")
        return out

    def sh(self, command, stdin=None, timeout=60, check=True):
        return self.run("sh", command, stdin=stdin, timeout=timeout, check=check).stdout

    def need(self, *programs):
        """Skip on real hardware, and fail in the VM, unless every program is
        in the session's PATH: on hardware the clients are the machine's own,
        and the skip names the one that is missing; the guest image has every
        client the scenarios start. The answer comes as a token, so a run that
        is down fails here instead of skipping."""
        for program in programs:
            if program not in self._installed:
                answer = self.sh(f"command -v {shlex.quote(program)} >/dev/null && echo yes || echo no")
                token = answer.split()[-1:]
                if token not in (["yes"], ["no"]):
                    raise RuntimeError(f"command -v {program}: {answer!r}")
                self._installed[program] = token == ["yes"]
            if self._installed[program]:
                continue
            if self.hw:
                pytest.skip(f"{program} is not installed on this machine")
            pytest.fail(f"{program} is missing from the guest image, which dev/rig/cloud-init.yaml "
                        "installs: rig provision")

    def foot_background(self, colour):
        """foot's `-o` for a background colour, under the first of
        FOOT_SECTIONS the installed foot takes, asked of it once per session.
        `-c /dev/null`, because --check-config fails wherever it finds no
        config file at all, whatever the override."""
        if self.foot_section is None:
            self.need("foot")
            answer = self.sh(f"for s in {' '.join(FOOT_SECTIONS)}; do "
                             "foot --check-config -c /dev/null -o $s.background=000000 "
                             ">/dev/null 2>&1 && { echo $s; exit; }; echo $s $?; done; echo none")
            token = answer.split()[-1:]
            if token not in [[name] for name in (*FOOT_SECTIONS, "none")]:
                raise RuntimeError(f"foot's colour section: {answer!r}")
            self.foot_section = token[0]
            if self.foot_section == "none":
                exits = re.findall(rf"^({'|'.join(FOOT_SECTIONS)}) (\d+)$", answer, re.M)
                self.foot_refusal = (
                    f"foot --check-config accepted neither {' nor '.join(FOOT_SECTIONS)} as the "
                    "section of a background colour (-c /dev/null -o SECTION.background=000000): "
                    + ", ".join(f"exit status {code} for {name}" for name, code in exits))
        if self.foot_section == "none":
            if self.hw:
                pytest.skip(self.foot_refusal)
            pytest.fail(self.foot_refusal)
        return f"{self.foot_section}.background={colour}"

    def sh_bytes(self, command, timeout=60):
        return self.run("sh", command, timeout=timeout, text=False).stdout

    def put(self, path, data):
        """Write `data` (text or bytes) to `path` in the session user's files."""
        directory = path.rsplit("/", 1)[0]
        self.run("sh", f"mkdir -p {directory} && cat > {path}", stdin=data,
                 text=isinstance(data, str))

    def shot(self, name, head=0):
        """A screenshot taken from outside the guest; returns its path. On
        real hardware, a grim of the scenarios' output."""
        if self.hw:
            return Path(self.run("shot", name, "--output", self.output).stdout.strip()
                        .splitlines()[-1])
        return Path(self.run("shot", name, "--head", str(head)).stdout.strip())

    def grab(self, label):
        """A grim shot of the scenarios' output, decoded. The file goes at
        once (a run takes dozens); the last few stay for a failure's dump."""
        self._grabs += 1
        name = re.sub(r"[^A-Za-z0-9._-]+", "-", f"{self._grabs:03d}-{label}")
        name = re.sub(r"\.{2,}", ".", name)[:90] + ".ppm"
        path = self.shot(name)
        data = path.read_bytes()
        path.unlink()
        self.recent_shots.append((name, data))
        return read_ppm(data)

    def head(self, index, size):
        """Plug display `index` at "WxH", or unplug it with "off"."""
        if self.hw:
            pytest.skip(NO_HEADS)
        self.run("head", str(index), size)

    def relogin(self):
        """A real logout and login (login mode only)."""
        if self.hw:
            pytest.skip(NO_RELOGIN)
        self.run("relogin", timeout=180)

    def wait_outputs(self, count, timeout=15):
        def outputs():
            listed = self.state()["outputs"]
            return listed if len(listed) == count else None
        return self.wait_for(outputs, f"{count} outputs", timeout, error=WaitTimeout)

    def msg(self, *args):
        """`driftwm msg --json ARGS` in the guest: the reply's Ok payload."""
        reply = json.loads(self.run("msg", "--json", *map(str, args)).stdout)
        if "Ok" not in reply:
            raise RuntimeError(f"msg {args}: {reply}")
        return reply["Ok"]

    def state(self):
        return self.msg("state")["State"]

    def windows(self):
        return self.state()["windows"]

    def window(self, wid):
        return next((w for w in self.windows() if w["id"] == wid), None)

    def camera(self):
        return tuple(self.state()["camera"])

    def zoom(self):
        return self.state()["zoom"]

    def cursor(self):
        return self.msg("cursor")["Cursor"]

    def cursor_to(self, output):
        """Put the pointer on `output` with the send-cursor-to-output action,
        the way there without an input device, and return the direction
        taken: None when it is there already."""
        if self.cursor()["output"] == output:
            return None
        for direction in ("right", "left", "down", "up"):
            self.msg("action", "send-cursor-to-output", direction)
            if self.cursor()["output"] == output:
                return direction
        raise RuntimeError(f"send-cursor-to-output reached no {output}")

    def settle(self, read, interval=0.15, timeout=10, *, error=AssertionError):
        """Read until two reads in a row agree, and return that value."""
        deadline = time.monotonic() + timeout
        previous = read()
        while True:
            time.sleep(interval)
            current = read()
            if current == previous:
                return current
            if time.monotonic() > deadline:
                raise error(f"did not settle in {timeout} s: {previous} -> {current}")
            previous = current

    def wait_for(self, read, what, timeout=10, interval=0.1, *, error=AssertionError):
        deadline = time.monotonic() + timeout
        while True:
            value = read()
            if value:
                return value
            if time.monotonic() > deadline:
                raise error(f"timed out after {timeout} s waiting for {what}")
            time.sleep(interval)

    def wait_window(self, app_id=None, pid=None, timeout=15):
        """A window that is placed, at its real size, and holding still."""

        def find():
            for w in self.windows():
                if app_id is not None and w["app_id"] != app_id:
                    continue
                if pid is not None and w.get("pid") != pid:
                    continue
                if w["size"][0] > 20 and w["size"][1] > 20:
                    return w
            return None

        found = self.wait_for(find, f"a window app_id={app_id} pid={pid}", timeout,
                              error=WaitTimeout)
        return self.settle(lambda: self.window(found["id"]), error=WaitTimeout)

    def client(self, app_id, *args):
        """A foot window with the given app_id."""
        command = shlex.join(["foot", "--app-id", app_id, *args])
        self.sh(f"setsid -f {command} >/dev/null 2>&1")
        return self.wait_window(app_id=app_id)

    def spawn(self, argv):
        """Start a client detached, without waiting for its window."""
        self.sh(f"setsid -f {shlex.join(argv)} >/dev/null 2>&1")

    def wev(self):
        """A wev window with its event log; wev has no app_id option, so it
        is found by its pid."""
        self.need("wev")
        log = f"/tmp/rig-wev-{time.monotonic_ns()}.log"
        pid = int(self.sh(
            f"setsid -f bash -c 'echo $$ > {log}.pid; exec stdbuf -oL wev > {log} 2>&1'; "
            f"for i in $(seq 50); do [ -s {log}.pid ] && break; sleep 0.05; done; cat {log}.pid"))
        window = self.wait_window(pid=pid)
        return Wev(self, log, pid, window["id"])

    def inp(self, ops, timeout=90):
        """Run one op list through the long-lived input tool; returns its
        output lines and raises when the list aborted. The timeout outlasts
        the tool's own 60 s limit per list, so its abort arrives first."""
        if self.hw:
            pytest.skip(NO_INPUT)
        try:
            if self._serve is None or self._serve.poll() is not None:
                self._serve = subprocess.Popen([str(RIG), "input", "--serve"],
                                               stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                               text=True, bufsize=1)
                self._read_reply(30)
            self._serve.stdin.write(ops.strip() + "\n")
            self._serve.stdin.flush()
            reply = self._read_reply(timeout)
        except BaseException:
            # The tool may still answer this list later, and the next call
            # would read that answer as its own.
            self._serve.kill()
            self._serve = None
            raise
        if not reply["ok"]:
            raise RuntimeError(f"input aborted: {reply['error']}\n" + "\n".join(reply["lines"]))
        return reply["lines"]

    def _read_reply(self, timeout):
        ready, _, _ = select.select([self._serve.stdout], [], [], timeout)
        if not ready:
            raise RuntimeError(f"the input tool did not answer in {timeout} s")
        line = self._serve.stdout.readline()
        if not line:
            raise RuntimeError("the input tool exited")
        return json.loads(line)

    def close(self):
        if self._serve and self._serve.poll() is None:
            self._serve.stdin.close()
            try:
                self._serve.wait(timeout=15)
            except subprocess.TimeoutExpired:
                self._serve.kill()

    def trace(self, seconds, launch=None, poll=False, after=None, timeout=None, grab=None,
              flips=False):
        """State snapshots timestamped in the guest (dev/rig/probe.py); with
        `grab`, an output's name and a directory, grim shots of that output
        taken back to back meanwhile; with `flips`, each frame put on screen."""
        return Trace.parse(self.sh(self._trace_command(seconds, launch, poll, after, grab, flips),
                                   stdin=self._probe(), timeout=timeout or seconds + 30))

    def trace_start(self, seconds, launch=None, poll=False, after=None):
        """The same, running while the test does other things."""
        command = [str(RIG), *self.target, "sh", self._trace_command(seconds, launch, poll, after)]
        if not self.hw:
            proc = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                    text=True)
            return RunningTrace(proc, seconds + 30)
        proc = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)
        proc.stdin.write(self._probe())
        proc.stdin.close()
        return RunningTrace(proc, seconds + 30)

    def _probe(self):
        # The test user on real hardware cannot read the checkout, so the
        # probe arrives on stdin there.
        return (RIG.parent / "probe.py").read_text() if self.hw else None

    def _trace_command(self, seconds, launch, poll, after, grab=None, flips=False):
        probe = "-" if self.hw else "/mnt/rig/probe.py"
        command = ["python3", probe, "trace", "--seconds", str(seconds)]
        if grab:
            command += ["--grab", ":".join(grab)]
        if flips:
            command += ["--flips"]
        if launch:
            command += ["--launch", launch]
        if poll:
            command.append("--poll")
        if after is not None:
            command += ["--after", str(after)]
        return shlex.join(command)

    def start(self, config, mode="direct"):
        """Write and check `config`, then start a fresh compositor on it. On
        real hardware the run keeps its one compositor and reloads instead."""
        if self.hw:
            if mode != "direct":
                pytest.skip(NO_LOGIN)
            self.reload(config)
            return
        text = to_toml(config)
        checked = self.sh(f"mkdir -p ~/.config/driftwm && cat > {CONFIG} && "
                          f"driftwm --check-config --config {CONFIG} 2>&1", stdin=text)
        # A warning drops the binding it names without failing the check.
        if not checked.strip().endswith("Config OK"):
            raise RuntimeError(f"config not clean:\n{checked}\n{text}")
        args = ["restart"] + ([f"--{mode}"] if mode != "direct" else [])
        self.run(*args, timeout=120)

    def pick_output(self):
        """The output the hardware scenarios shoot and measure: the active
        one, which new windows open on and `msg camera` and `zoom` move."""
        outputs = self.state()["outputs"]
        if not outputs:
            raise RuntimeError("the compositor reports no output")
        self.output = next((o for o in outputs if o["active"]), outputs[0])["name"]
        self.output_count = len(outputs)
        self.start_outputs = outputs

    def output_info(self, state=None):
        state = state or self.state()
        return next(o for o in state["outputs"] if o["name"] == self.output)

    def scale(self, image, state=None):
        """Shot pixels per logical pixel (the state carries no scale)."""
        return image.width / self.output_info(state)["size"][0]

    def reload(self, config):
        """Write `config` beside the live file, check it, move it over the
        live one and wait for the compositor's reload: a bad file never goes
        live. The background is rebuilt only on the next frame, so a shader
        error shows after a shot, not here."""
        # A unique first line, so the text always changes.
        text = f"# rig {time.time_ns()}\n" + to_toml(config)
        new = CONFIG + ".rig-new"
        checked = self.sh(f"mkdir -p ~/.config/driftwm && cat > {new} && "
                          f"{{ driftwm --check-config --config {new} 2>&1 || true; }}", stdin=text)
        # A warning drops the binding it names without failing the check.
        if not checked.strip().endswith("Config OK"):
            self.sh(f"rm -f {new}", check=False)
            raise RuntimeError(f"config not clean:\n{checked}\n{text}")
        mark = self.log_mark()
        self.sh(f"mv -f {new} {CONFIG}")
        self.wait_for(lambda: any(RELOADED in line for line in self.log_since(mark)),
                      f"a new '{RELOADED}' line", timeout=10, interval=0.2, error=WaitTimeout)

    def logs(self, prev=False):
        """The compositor's log for the current run, or the run before."""
        out = self.run("logs", *(["--prev"] if prev else []), check=not prev)
        if out.returncode != 0:
            return []
        lines = out.stdout.splitlines()
        # A line still being written is left whole for the next read, so a
        # mark never falls inside one.
        return lines[:-1] if lines and not out.stdout.endswith("\n") else lines

    def _invocation(self):
        status = self.run("status")
        found = re.search(r"^invocation:\s*(\S+)", status.stdout, re.M)
        return found and found[1]

    def log_mark(self):
        """A point in the log: the run's invocation and the line count."""
        return self._invocation(), len(self.logs())

    def read_log(self, mark):
        """The lines after `mark`, and the mark where they end."""
        invocation, count = mark
        now = self._invocation()
        lines = self.logs()
        if now == invocation and len(lines) >= count:
            return lines[count:], (now, len(lines))
        # A restart in between: the old run's tail, then all of the new one.
        return self.logs(prev=True)[count:] + lines, (now, len(lines))

    def log_since(self, mark):
        return self.read_log(mark)[0]

    def begin_log(self):
        """Keep the run's start, up to its first reload, for the hardware start
        scenario, and begin the chain of log windows the scenarios check one
        after another: at the run's first line, or at the log's end on a run
        an earlier test session already reloaded, which checked its own."""
        invocation, lines = self._invocation(), self.logs()
        reloaded = next((i for i, line in enumerate(lines) if RELOADED in line), None)
        self.first_start = lines[:reloaded]
        self.checked = (invocation, 0 if reloaded is None else len(lines))

    def deny_lines(self, since):
        return [line for line in self.log_since(since) if denied(line)]

    def assert_log_clean(self, since):
        bad = self.deny_lines(since)
        assert bad == [], "deny-listed log lines:\n" + "\n".join(bad)

    def accept_log(self):
        """The log so far was expected: the scenario's own check after it
        reads only later lines."""
        self.log_start = self.log_mark()

    def tidy(self):
        """An empty canvas at the origin for the next scenario on the same
        compositor. Setting the camera also leaves fullscreen."""
        self.msg("camera", "--", 0, 0)

        def open_windows():
            state = self.state()
            return [w["id"] for key in ("windows", "fullscreen", "pinned")
                    for w in state.get(key, [])]

        for _ in range(2):
            for wid in open_windows():
                self.run("msg", "close", "--id", str(wid), check=False)
            try:
                self.wait_for(lambda: not open_windows(), "every window closed", timeout=5,
                              error=WaitTimeout)
                break
            except WaitTimeout:
                pass
        # Children a closed window leaves, and clients that ignore a close;
        # never the compositor.
        self.sh("pkill -x alacritty; pkill -x foot; pkill -x kitty; pkill -x wev; true", check=False)
        self.wait_for(lambda: not open_windows(), "every window gone", timeout=10,
                      error=WaitTimeout)
        self.msg("camera", "--", 0, 0)
        self.msg("zoom", 1)
        self.settle(self.state, error=WaitTimeout)

    def dump(self, name):
        """What a failed scenario leaves for triage."""
        where = self.artifacts / re.sub(r"[^A-Za-z0-9_.-]+", "_", name)
        where.mkdir(parents=True, exist_ok=True)
        for shot_name, data in self.recent_shots:
            (where / shot_name).write_bytes(data)
        if self.hw:
            for file, args in (("state.json", ["msg", "--json", "state"]),
                               ("log.txt", ["logs", "-n", "300"])):
                out = self.run(*args, check=False)
                (where / file).write_text(out.stdout + out.stderr)
            shot = self.run("shot", f"failure-{time.monotonic_ns()}.png", "--output", self.output,
                            check=False)
            if shot.returncode == 0:
                Path(shot.stdout.strip().splitlines()[-1]).rename(where / "failure.png")
            return
        for file, args in (("state.json", ["msg", "--json", "state"]),
                           ("journal.txt", ["logs", "-n", "300"]),
                           ("system-journal.txt", ["sh", "--root", "journalctl -b --no-pager "
                                                   "-o short-precise --since -5min"])):
            out = self.run(*args, check=False)
            (where / file).write_text(out.stdout + out.stderr)
        for log in self.sh(f"ls {HOMES}/*/*.log", check=False).split():
            (where / log.removeprefix(f"{HOMES}/").replace("/", "-")).write_text(
                self.sh(f"tail -n 3000 {log}", check=False))
        for head in range(len(getattr(self, "plugged", [0]))):
            shot = self.run("shot", f"failure-{time.monotonic_ns()}-head{head}.png", "--head",
                            str(head), check=False)
            if shot.returncode == 0:
                Path(shot.stdout.strip()).rename(where / f"head{head}.png")


class Wev:
    LINE = re.compile(r"^\[\s*\d+:\s*(\S+)\] (\w+): (.*)$")

    def __init__(self, rig, log, pid, wid):
        self.rig, self.log, self.pid, self.id = rig, log, pid, wid

    def lines(self):
        return self.rig.sh(f"cat {self.log}").splitlines()

    def mark(self):
        """A point in the log; pass it as `since` to see only later events."""
        return len(self.lines())

    def events(self, since=0):
        """(interface, event, text) per event, with a key's `sym:` line
        folded into its text."""
        out = []
        for line in self.lines()[since:]:
            if m := self.LINE.match(line):
                out.append([m[1], m[2], m[3]])
            elif out and line.strip().startswith("sym:"):
                out[-1][2] += "; " + line.strip()
        return [tuple(e) for e in out]

    def buttons(self, since=0):
        """(button name, pressed) per wl_pointer button event."""
        out = []
        for iface, event, text in self.events(since):
            if iface == "wl_pointer" and event == "button":
                m = re.search(r"button: \d+ \((\w+)\), state: (\d)", text)
                out.append((m[1], m[2] == "1"))
        return out

    def click(self):
        """A plain left click on wev, once wev has logged it: a check that wev
        saw no button proves nothing unless wev was still taking them."""
        before = self.mark()
        self.rig.inp(f"goto-window {self.id} , click left")
        self.rig.wait_for(lambda: ("left", False) in self.buttons(since=before),
                          "a left click at wev", error=WaitTimeout)

    def keys(self, since=0):
        """(keysym name, pressed) per wl_keyboard key event."""
        out = []
        for iface, event, text in self.events(since):
            # A key whose sym line is not logged yet is left for the next read.
            if iface == "wl_keyboard" and event == "key" and (
                    m := re.search(r"state: (\d).*sym: (\S+)", text)):
                out.append((m[2], m[1] == "1"))
        return out


class Trace(list):
    """probe.py records: dicts with `t` (guest seconds) and `state`."""

    @classmethod
    def parse(cls, text):
        return cls(json.loads(line) for line in text.splitlines() if line.startswith("{"))

    def states(self, src="sub"):
        return [(r["t"], r["state"]) for r in self if r.get("src") == src]

    def cameras(self):
        return [(t, *s["camera"]) for t, s in self.states()]

    def grabs(self):
        """(t0, t1, path) per grim shot: the frame was drawn between the two."""
        return [(r["t0"], r["t1"], r["grab"]) for r in self if "grab" in r]

    def flips(self):
        """(t, CRTC) per frame put on screen."""
        return [(r["t"], r["flip"]) for r in self if "flip" in r]

    def screen_of(self, start, end):
        """The CRTC that flipped most between `start` and `end`: the one
        showing what moved then."""
        counts = {}
        for t, crtc in self.flips():
            if start <= t <= end:
                counts[crtc] = counts.get(crtc, 0) + 1
        return max(counts, key=counts.get, default=None)


class RunningTrace:
    def __init__(self, proc, timeout):
        self.proc, self.timeout = proc, timeout

    def result(self):
        out, err = self.proc.communicate(timeout=self.timeout)
        if self.proc.returncode != 0:
            raise RuntimeError(f"trace failed: {err}")
        return Trace.parse(out)


def fit_speed(samples):
    """Least-squares slope of (t, x, y) samples: (vx, vy) in px per second."""
    n = len(samples)
    if n < 3:
        raise RuntimeError(f"too few samples for a speed: {n}")
    mt = sum(s[0] for s in samples) / n
    var = sum((s[0] - mt) ** 2 for s in samples)
    slopes = []
    for axis in (1, 2):
        m = sum(s[axis] for s in samples) / n
        slopes.append(sum((s[0] - mt) * (s[axis] - m) for s in samples) / var)
    return tuple(slopes)


def pytest_addoption(parser):
    parser.addoption("--hw", action="store_true",
                     help="run against the real-hardware target (dev/rig/rig --hw)")


def pytest_configure(config):
    config.addinivalue_line("markers", "config(overrides): merged over BASE_CONFIG for this test")
    config.addinivalue_line("markers", "session_mode(mode): direct (default), login or tty")
    config.addinivalue_line("markers", "heads(n): plug n displays for this test")
    config.addinivalue_line("markers", "hw: a real-hardware scenario: runs only with --hw")
    config.addinivalue_line("markers", "vm_only(reason): skipped with --hw, for that reason")
    config.addinivalue_line("markers", "seconds(n): this scenario's time limit, for SCENARIO_SECONDS")


def pytest_collection_modifyitems(config, items):
    hw = config.getoption("--hw")
    for item in items:
        vm_only = item.get_closest_marker("vm_only")
        if hw and vm_only:
            item.add_marker(pytest.mark.skip(reason=vm_only.args[0]))
        elif not hw and item.get_closest_marker("hw"):
            item.add_marker(pytest.mark.skip(
                reason="real-hardware scenario: run it with dev/rig/rig --hw test"))


def pytest_terminal_summary(terminalreporter):
    section = Rig.current and Rig.current.foot_section
    if section and section != "none":
        terminalreporter.write_line(f"foot takes its colours under [{section}]")


@pytest.hookimpl(wrapper=True, tryfirst=True)
def pytest_runtest_makereport(item, call):
    report = yield
    setattr(item, f"rep_{report.when}", report)
    return report


@pytest.fixture(scope="session")
def rig_vm(request):
    hw = request.config.getoption("--hw")
    status = subprocess.run([str(RIG), *(["--hw"] if hw else []), "status"], capture_output=True,
                            text=True, timeout=60)
    # `rig test` brings its target up before pytest starts, so down there
    # means it died mid-run.
    in_rig_test = bool(os.environ.get("RIG_TEST"))
    if hw and status.returncode != 0 and status.stdout.strip().splitlines()[-1:] == ["down"]:
        if in_rig_test:
            pytest.fail("the rig run went down during rig --hw test")
        pytest.skip("no rig run is up: run dev/rig/rig --hw test (or rig --hw up first)")
    if not hw and status.returncode != 0 and status.stdout.strip() == "down":
        if in_rig_test:
            pytest.fail("the rig VM went down during rig test")
        pytest.skip("no rig VM is up: run dev/rig/rig test (or rig up first)")
    # A VM that is up but does not answer must fail the run, not skip it.
    if status.returncode != 0:
        pytest.fail(f"rig status failed:\n{status.stdout}{status.stderr}")
    artifacts = Path(os.environ.get("RIG_ARTIFACTS") or
                     REPO / "target" / "rig" / time.strftime("pytest-%Y%m%d-%H%M%S"))
    artifacts.mkdir(parents=True, exist_ok=True)
    vm = Rig(artifacts, hw=hw)
    Rig.current = vm
    if hw:
        vm.pick_output()
        vm.begin_log()
    else:
        # A run killed in the middle leaves them changed.
        vm.run("sh", "--root", DEVICES_BACK)
    yield vm
    vm.close()
    if hw:
        lines, vm.checked = vm.read_log(vm.checked)
        bad = [line for line in lines if denied(line)]
        if bad:
            pytest.fail("deny-listed log lines after the last scenario:\n" + "\n".join(bad))


@pytest.fixture
def apps_disk(rig_vm):
    """Skips a scenario whose programs are on the disk of real apps, when the
    VM has none. Built before `rig`, so no compositor starts for a skip."""
    if "yes" not in rig_vm.sh(f"test -f {APPS_DISK}/etc/rig-apps && echo yes || echo no"):
        pytest.skip("this VM has no disk of real apps: dev/rig/rig down, then dev/rig/rig "
                    "provision --apps, then dev/rig/rig up")


# The next two change the guest's devices. Neither asks for `rig`, so the
# scenario's compositor starts after the change and its time limit and failure
# dump are over before the change is undone.


@pytest.fixture
def shared_buffers(rig_vm, apps_disk):
    """Clients can hand the compositor dmabufs, as on a real GPU: the VM's
    render node cannot allocate any, its display node can, so for this test
    the render node's path leads there."""
    rig_vm.run("sh", "--root", f"cp -a /dev/dri/card0 {RENDER_NODE}.new && "
               f"mv {RENDER_NODE} {RENDER_NODE}.real && mv {RENDER_NODE}.new {RENDER_NODE}")
    yield
    rig_vm.run("sh", "--root", DEVICES_BACK)


@pytest.fixture
def virtual_gpu(rig_vm, apps_disk):
    """The kernel's virtual display driver (vkms) with one display of
    1024x768, for a compositor configured with VIRTUAL_GPU. Clients can
    allocate buffers of any format there, where the VM's own display takes
    only 32 bits a pixel."""
    rig_vm.run("sh", "--root", VKMS)
    yield
    rig_vm.run("sh", "--root", DEVICES_BACK)


def scenario_on_hardware(request, rig):
    """The `rig` fixture on real hardware: the run's one compositor, reloaded
    onto BASE_CONFIG_HW plus the test's `config` marker, emptied after the
    test, and its log held to the deny-list from where the scenario before
    stopped reading to the end of this one's tidying."""
    heads = request.node.get_closest_marker("heads")
    if heads and heads.args[0] > 1:
        pytest.skip(NO_HEADS)
    mode = request.node.get_closest_marker("session_mode")
    if mode and mode.args[0] != "direct":
        pytest.skip(NO_LOGIN)
    config = BASE_CONFIG_HW
    for marker in reversed(list(request.node.iter_markers("config"))):
        config = merge(config, marker.args[0])
    rig.config = config
    rig.log_start = rig.checked
    try:
        try:
            rig.reload(config)
            rig.wait_outputs(rig.output_count)
        except BaseException:
            signal.alarm(0)
            rig.dump(request.node.nodeid)
            raise
        yield rig
        signal.alarm(0)
        if getattr(request.node, "rep_call", None) and request.node.rep_call.failed:
            rig.dump(request.node.nodeid)
    finally:
        signal.alarm(0)
        try:
            rig.tidy()
        finally:
            lines, rig.checked = rig.read_log(rig.log_start)
    bad = [line for line in lines if denied(line)]
    # Not an assert: pytest holds a teardown error to the test's xfail too.
    if bad:
        pytest.fail("deny-listed log lines:\n" + "\n".join(bad))


@pytest.fixture
def rig(request, rig_vm):
    """A fresh compositor on BASE_CONFIG plus the test's `config` marker; on
    real hardware, the run's one compositor reloaded (scenario_on_hardware)."""
    limit = request.node.get_closest_marker("seconds")
    limit = limit.args[0] if limit else SCENARIO_SECONDS

    def timeout(_signum, _frame):
        raise ScenarioTimeout(f"scenario ran past {limit} s")

    previous = signal.signal(signal.SIGALRM, timeout)
    signal.alarm(limit)
    if rig_vm.hw:
        try:
            yield from scenario_on_hardware(request, rig_vm)
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, previous)
        return
    heads = request.node.get_closest_marker("heads")
    rig_vm.plugged = list(range(heads.args[0] if heads else 1))
    for index in range(1, HEADS_MAX):
        rig_vm.head(index, "1920x1080" if index in rig_vm.plugged else "off")
    config = BASE_CONFIG
    for marker in reversed(list(request.node.iter_markers("config"))):
        config = merge(config, marker.args[0])
    mode = request.node.get_closest_marker("session_mode")
    rig_vm.config = config
    try:
        try:
            rig_vm.start(config, mode=mode.args[0] if mode else "direct")
            rig_vm.wait_outputs(len(rig_vm.plugged))
        except BaseException:
            signal.alarm(0)
            rig_vm.dump(request.node.nodeid)
            raise
        yield rig_vm
        signal.alarm(0)
        if getattr(request.node, "rep_call", None) and request.node.rep_call.failed:
            rig_vm.dump(request.node.nodeid)
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)
        for index in rig_vm.plugged[1:]:
            rig_vm.head(index, "off")
        rig_vm.plugged = [0]

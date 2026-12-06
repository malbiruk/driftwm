#!/usr/bin/env python3
"""Watch driftwm's state from inside the rig guest, with guest-side clocks.

    probe.py trace --seconds S [--launch CMD] [--poll] [--after S] [--grab OUTPUT:DIR] [--flips]

Subscribes to the compositor (one snapshot per rendered frame while state
changes) and prints one JSON line per snapshot: {"t": seconds, "src": "sub",
"state": {...}}, with `t` on CLOCK_MONOTONIC. --poll adds a tight loop of
state requests ("src": "poll") for things that may never reach a frame.
--launch starts CMD detached once the subscription is live (and with --poll,
once the first poll is answered), and prints {"t": ..., "launched": pid}.
--after stops S seconds after the last snapshot instead of at --seconds, once
something has arrived. --grab takes grim shots of OUTPUT into DIR back to
back while the trace runs, each as {"t0": ..., "t1": ..., "grab": path}; a
shot makes the compositor draw a frame for it, so it shows what the screen
would, not what it did. --flips watches what it did without waking anything:
each CRTC's scanned-out framebuffer, read from KMS every millisecond, printed
as {"t": ..., "flip": "card0:40"} on each change.

Timing measured here carries no ssh latency, which is why camera speeds are
taken from this and never from a recording or from the host.
"""

import argparse
import ctypes
import fcntl
import glob
import json
import os
import socket
import struct
import subprocess
import sys
import threading
import time


def socket_path():
    if path := os.environ.get("DRIFTWM_SOCKET"):
        return path
    runtime, display = os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]
    return os.path.join(runtime, "driftwm", f"ipc-{display}.sock")


def connect():
    sock = socket.socket(socket.AF_UNIX)
    sock.connect(socket_path())
    return sock, sock.makefile("rw")


def request(stream, name):
    stream.write(json.dumps(name) + "\n")
    stream.flush()
    reply = json.loads(stream.readline())
    if "Ok" not in reply:
        raise RuntimeError(f"{name}: {reply}")
    return reply["Ok"]


def grabber(output, directory, stop, emit):
    """grim shots of `output` one after another into `directory` until
    `stop`, each with the times its grim ran between: the frame it holds was
    drawn in that span."""
    os.makedirs(directory, exist_ok=True)
    count = 0
    while not stop.is_set():
        path = os.path.join(directory, f"{count:03d}.ppm")
        t0 = time.monotonic()
        done = subprocess.run(["grim", "-o", output, "-t", "ppm", path],
                              stdin=subprocess.DEVNULL, capture_output=True)
        t1 = time.monotonic()
        if done.returncode != 0:
            emit({"t": t1, "grab_failed": done.stderr.decode(errors="replace")})
            return
        emit({"t0": t0, "t1": t1, "grab": path})
        count += 1


def drm_iowr(number, size):
    return 3 << 30 | size << 16 | ord("d") << 8 | number


# struct drm_mode_card_res and struct drm_mode_crtc, from drm_mode.h.
GET_RESOURCES = drm_iowr(0xA0, 64)
GET_CRTC = drm_iowr(0xA1, 104)


def crtc_ids(fd):
    res = bytearray(64)
    fcntl.ioctl(fd, GET_RESOURCES, res)
    (count,) = struct.unpack_from("<I", res, 36)
    ids = (ctypes.c_uint32 * max(count, 1))()
    res = bytearray(64)
    struct.pack_into("<Q", res, 8, ctypes.addressof(ids))
    struct.pack_into("<I", res, 36, count)
    fcntl.ioctl(fd, GET_RESOURCES, res)
    return list(ids[:count])


def scanned_out(fd, crtc):
    reply = bytearray(104)
    struct.pack_into("<I", reply, 12, crtc)
    fcntl.ioctl(fd, GET_CRTC, reply)
    return struct.unpack_from("<I", reply, 16)[0]


def flipper(stop, emit):
    """The framebuffer each CRTC scans out, polled until `stop`: a change is
    a frame the compositor put on screen. Reading it needs no DRM master."""
    crtcs = []
    for path in sorted(glob.glob("/dev/dri/card*")):
        try:
            fd = os.open(path, os.O_RDWR | os.O_CLOEXEC)
            crtcs += [(fd, f"{os.path.basename(path)}:{crtc}", crtc) for crtc in crtc_ids(fd)]
        except OSError:
            continue
    seen = {name: scanned_out(fd, crtc) for fd, name, crtc in crtcs}
    while not stop.is_set():
        for fd, name, crtc in crtcs:
            fb = scanned_out(fd, crtc)
            if fb != seen[name]:
                seen[name] = fb
                emit({"t": time.monotonic(), "flip": name})
        time.sleep(0.001)


def trace(args):
    out_lock = threading.Lock()
    stop = threading.Event()
    polled = threading.Event()
    last = [time.monotonic(), False]

    def emit(record):
        with out_lock:
            print(json.dumps(record), flush=True)

    sock, _ = connect()
    sock.sendall(json.dumps("Subscribe").encode() + b"\n")
    sock.settimeout(0.1)
    start = time.monotonic()

    def received():
        """(time read, event) per line of the subscription, until the trace's
        time is up. The ack and the first snapshot come back to back, so the
        whole stream goes through this one reader: a buffered reader for the
        ack would swallow the snapshot."""
        buffer = b""
        while True:
            now = time.monotonic()
            if now - start >= args.seconds:
                return
            if args.after is not None and last[1] and now - last[0] >= args.after:
                return
            try:
                chunk = sock.recv(1 << 16)
            except socket.timeout:
                continue
            if not chunk:
                return
            stamp = time.monotonic()
            buffer += chunk
            while b"\n" in buffer:
                line, buffer = buffer.split(b"\n", 1)
                yield stamp, json.loads(line)

    def poller():
        _, poll_stream = connect()
        while not stop.is_set():
            state = request(poll_stream, "State")["State"]
            emit({"t": time.monotonic(), "src": "poll", "state": state})
            polled.set()
            # Fast enough to catch a listing that lives a few milliseconds,
            # slow enough to leave the compositor its frames.
            time.sleep(0.002)

    events = received()
    _, ack = next(events, (None, None))
    if ack is None:
        raise RuntimeError("Subscribe: the compositor sent no ack")
    if "Ok" not in ack:
        raise RuntimeError(f"Subscribe: {ack}")
    if args.poll:
        threading.Thread(target=poller, daemon=True).start()
        # Bounded, so a poller that died fails the trace instead of hanging it.
        if not polled.wait(max(0.0, start + args.seconds - time.monotonic())):
            raise RuntimeError(f"the poller had no state in {args.seconds:g} s")
    if args.grab:
        threading.Thread(target=grabber, args=(*args.grab.split(":", 1), stop, emit),
                         daemon=True).start()
    if args.flips:
        threading.Thread(target=flipper, args=(stop, emit), daemon=True).start()
    if args.launch:
        child = subprocess.Popen(["bash", "-c", args.launch], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 start_new_session=True)
        emit({"t": time.monotonic(), "launched": child.pid})
    for stamp, event in events:
        if "State" in event:
            emit({"t": stamp, "src": "sub", "state": event["State"]})
            last[0], last[1] = stamp, True
    stop.set()


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    t = sub.add_parser("trace")
    t.add_argument("--seconds", type=float, required=True)
    t.add_argument("--launch")
    t.add_argument("--poll", action="store_true")
    t.add_argument("--after", type=float)
    t.add_argument("--grab", metavar="OUTPUT:DIR")
    t.add_argument("--flips", action="store_true")
    args = parser.parse_args()
    trace(args)


if __name__ == "__main__":
    sys.exit(main())

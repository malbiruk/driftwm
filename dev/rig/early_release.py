#!/usr/bin/env python3
"""Count the buffers a compositor hands back too early to a client with explicit
sync (wp_linux_drm_syncobj_manager_v1).

    early_release.py [--seconds S] [--pool N] [--size WxH] [--fullscreen]

Shows one window and commits a pool of dmabufs in turn, one per frame callback,
each with a release timeline of its own, as Mesa's Vulkan does. They are filled
once, before the first commit, so all GPU work on them after that is the
compositor's. When a release point signals, the dmabuf is polled for POLLOUT at
once: not ready means that a GPU job that has the buffer still runs, so it came
back too early, and a client that draws again draws into a picture being read.

At the end it prints one JSON line: "commits", "releases" (points that
signalled), "early" (those with a GPU job still running), "no_free" (how often a
frame was due and no buffer was free) and "longest_wait" (for a free one, in
seconds).

"early" counts whole jobs: one that keeps the buffer bound without reading it
counts too. 0 proves little by itself:
- The poll sees only the fences that the kernel's driver puts on the dmabuf.
  amdgpu puts one there for another process that reads it with OpenGL. Other
  drivers are not checked, and one that puts none there gives 0 whatever the
  compositor does.
- A job that ends before this process has woken up is missed. A larger window
  makes it longer.
- A monitor that still shows the buffer directly is no GPU job.
So first run it against a build that hands buffers back without waiting for the
GPU: a 0 counts only where that build gives more.

Exits with 3 if the compositor doesn't offer the protocol. Needs nothing beyond
python3, libgbm and libdrm."""

import argparse
import ctypes
import json
import os
import select
import struct
import sys
import time

from screencopy import (FORMAT_XRGB8888, GBM_BO_TRANSFER_WRITE, MOD_INVALID, MOD_LINEAR, Gbm, Wayland,
                        string, text, u32)

NOT_OFFERED = 3
FULLSCREEN = 2


class Timeline:
    """A DRM syncobj, whose points the client and the compositor signal."""

    def __init__(self, device):
        self.lib = ctypes.CDLL("libdrm.so.2", use_errno=True)
        self.device, self.handle = device, ctypes.c_uint32()
        self.call("drmSyncobjCreate", 0, ctypes.byref(self.handle))

    def call(self, name, *args):
        if getattr(self.lib, name)(self.device, *args):
            raise OSError(ctypes.get_errno(), f"{name}: {os.strerror(ctypes.get_errno())}")

    def export(self):
        fd = ctypes.c_int()
        self.call("drmSyncobjHandleToFD", self.handle, ctypes.byref(fd))
        return fd.value

    def signal(self, point):
        self.call("drmSyncobjTimelineSignal", ctypes.byref(self.handle),
                  ctypes.byref(ctypes.c_uint64(point)), 1)

    def notify(self, point, eventfd):
        """Have `eventfd` turn readable once `point` is signalled."""
        self.call("drmSyncobjEventfd", self.handle, ctypes.c_uint64(point), eventfd, 0)


class Buffer:
    """A filled dmabuf and the timeline its releases come on."""

    def __init__(self, gbm, width, height, shade):
        self.bo, self.linear = gbm.create(width, height, FORMAT_XRGB8888)
        address, stride, data = gbm.mapped(self.bo, width, height, GBM_BO_TRANSFER_WRITE)
        ctypes.memmove(address, bytes((shade, shade, shade, 0xFF)) * (stride // 4 * height), stride * height)
        gbm.lib.gbm_bo_unmap(self.bo, data)
        self.fd = gbm.lib.gbm_bo_get_fd(self.bo)
        self.idle = select.poll()
        self.idle.register(self.fd, select.POLLOUT)
        # The fill may be GPU work of its own.
        if not self.idle.poll(5000):
            raise RuntimeError("the GPU did not finish filling a buffer in 5 s")
        self.timeline = Timeline(gbm.fd)
        self.point = 0
        self.released = os.eventfd(0)
        self.out = False

    def in_use(self):
        """Whether a GPU job that has the buffer still runs."""
        return not self.idle.poll(0)


def size_arg(value):
    width, height = value.lower().split("x")
    return int(width), int(height)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=10)
    parser.add_argument("--pool", type=int, default=3, help="how many buffers (default 3)")
    parser.add_argument("--size", type=size_arg, default=(1920, 1080), metavar="WxH",
                        help="of the window (default 1920x1080)")
    parser.add_argument("--fullscreen", action="store_true",
                        help="the size is then the one the compositor asks for")
    args = parser.parse_args()

    wl = Wayland()
    offered = {}

    def on_global(opcode, body):
        if opcode == 0:
            interface, at = string(body, 4)
            offered.setdefault(interface, struct.unpack_from("<I", body) + struct.unpack_from("<I", body, at))

    registry = wl.new_id(on_global)
    wl.send(1, 1, u32(registry))
    wl.roundtrip()
    if "wp_linux_drm_syncobj_manager_v1" not in offered:
        print("the compositor doesn't offer wp_linux_drm_syncobj_manager_v1", file=sys.stderr)
        return NOT_OFFERED

    def bind(interface, version, handler=None):
        name, highest = offered.get(interface, (0, 0))
        if highest < version:
            raise RuntimeError(f"the compositor offers no {interface} version {version}")
        oid = wl.new_id(handler)
        wl.send(registry, 0, u32(name) + text(interface) + u32(version, oid))
        return oid

    modifiers, main_device = set(), []

    def on_dmabuf(opcode, body):
        if opcode == 1:
            fourcc, hi, lo = struct.unpack_from("<III", body)
            if fourcc == FORMAT_XRGB8888:
                modifiers.add(hi << 32 | lo)

    # Version 3 lists the modifiers as events, version 4 names the render node.
    dmabuf = bind("zwp_linux_dmabuf_v1", 3, on_dmabuf)
    dmabuf_v4 = bind("zwp_linux_dmabuf_v1", 4)
    wl.send(dmabuf_v4, 2, u32(wl.new_id(lambda opcode, body: opcode == 2 and main_device.append(
        struct.unpack_from("<Q", body, 4)[0]))))
    compositor, syncobj = bind("wl_compositor", 4), bind("wp_linux_drm_syncobj_manager_v1", 1)
    wm_base = bind("xdg_wm_base", 1, lambda opcode, body: wl.send(wm_base, 3, body))
    wl.roundtrip()
    node = os.path.realpath(f"/dev/char/{os.major(main_device[0])}:{os.minor(main_device[0])}")
    gbm = Gbm(node)

    def import_timeline(timeline):
        oid, fd = wl.new_id(), timeline.export()
        wl.send(syncobj, 2, u32(oid), fd=fd)
        os.close(fd)
        return oid

    # What the compositor asked for: the size in fullscreen, and the end.
    asked = {"size": args.size}

    def on_toplevel(opcode, body):
        if opcode == 0:
            width, height, length = struct.unpack_from("<iiI", body)
            if FULLSCREEN in struct.unpack_from(f"<{length // 4}I", body, 12) and width and height:
                asked["size"] = width, height
        elif opcode == 1:
            asked["close"] = True

    def on_xdg_surface(opcode, body):
        wl.send(xdg_surface, 4, body)
        asked["configured"] = True

    surface, xdg_surface, toplevel = wl.new_id(), wl.new_id(on_xdg_surface), wl.new_id(on_toplevel)
    wl.send(compositor, 0, u32(surface))
    wl.send(wm_base, 2, u32(xdg_surface, surface))
    wl.send(xdg_surface, 1, u32(toplevel))
    for opcode in (2, 3):
        wl.send(toplevel, opcode, text("early-release"))
    if args.fullscreen:
        wl.send(toplevel, 11, u32(0))
    points = wl.new_id()
    wl.send(syncobj, 1, u32(points, surface))
    wl.send(surface, 6)
    while "configured" not in asked:
        wl.dispatch()

    acquire = Timeline(gbm.fd)
    acquire_id = import_timeline(acquire)
    # Of every size so far, by the eventfd of the next release.
    buffers = {}
    poller = select.poll()
    poller.register(wl.sock, select.POLLIN)

    def make_pool(width, height):
        pool = []
        for i in range(args.pool):
            # Near-equal greys, so that the change from one to the next is no flashing.
            buffer = Buffer(gbm, width, height, 0x60 + 2 * (i % 8))
            modifier = gbm.lib.gbm_bo_get_modifier(buffer.bo)
            if modifier == MOD_INVALID and buffer.linear and MOD_LINEAR in modifiers:
                modifier = MOD_LINEAR
            params, buffer.id = wl.new_id(), wl.new_id()
            wl.send(dmabuf, 1, u32(params))
            layout = gbm.lib.gbm_bo_get_offset(buffer.bo, 0), gbm.lib.gbm_bo_get_stride(buffer.bo)
            wl.send(params, 1, u32(0, *layout, modifier >> 32, modifier & 0xFFFFFFFF), fd=buffer.fd)
            wl.send(params, 3, u32(buffer.id, width, height, FORMAT_XRGB8888, 0))
            wl.send(params, 0)
            buffer.timeline_id = import_timeline(buffer.timeline)
            buffers[buffer.released] = buffer
            poller.register(buffer.released, select.POLLIN)
            pool.append(buffer)
        return pool

    count = dict.fromkeys(("commits", "releases", "early", "no_free"), 0)
    longest_wait = 0
    size, pool = None, []
    due = [True]
    blocked = None
    progress = time.monotonic()
    end = progress + args.seconds
    while "close" not in asked and (now := time.monotonic()) < end:
        if due and size != asked["size"]:
            size = asked["size"]
            pool = make_pool(*size)
        free = next((buffer for buffer in pool if not buffer.out), None)
        if due and free:
            if blocked is not None:
                longest_wait, blocked = max(longest_wait, now - blocked), None
            pool.remove(free)
            pool.append(free)
            count["commits"] += 1
            acquire.signal(count["commits"])
            free.point += 1
            free.timeline.notify(free.point, free.released)
            free.out = True
            wl.send(points, 1, u32(acquire_id, 0, count["commits"]))
            wl.send(points, 2, u32(free.timeline_id, 0, free.point))
            wl.send(surface, 1, u32(free.id, 0, 0))
            wl.send(surface, 9, u32(0, 0, *size))
            due.clear()
            wl.send(surface, 3, u32(wl.new_id(lambda opcode, body: due.append(True))))
            wl.send(surface, 6)
            progress = now
        elif due and blocked is None:
            blocked = progress = now
            count["no_free"] += 1
        elif now - progress >= 1:
            what = "buffer came back" if due else "frame callback came"
            print(f"no {what} in the last second", file=sys.stderr, flush=True)
            progress = now
        ready = {fd for fd, _ in poller.poll(max(0, min(end, progress + 1) - now) * 1000)}
        for buffer in (buffers[fd] for fd in ready if fd in buffers):
            count["early"] += buffer.in_use()
            count["releases"] += 1
            os.eventfd_read(buffer.released)
            buffer.out = False
        if wl.sock.fileno() in ready:
            wl.dispatch()
    if blocked is not None:
        longest_wait = max(longest_wait, time.monotonic() - blocked)
    print(json.dumps({**count, "longest_wait": round(longest_wait, 4)}))
    return 0


if __name__ == "__main__":
    sys.exit(main())

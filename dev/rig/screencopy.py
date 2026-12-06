#!/usr/bin/env python3
"""Record an output the way a screen share does, and say per frame whether
it came out whole: wlr-screencopy `copy_with_damage` into a pool of GBM
dmabufs taken in turn, each pool buffer filled with a marker colour before
its first use.

    screencopy.py OUTPUT REFERENCE.ppm X0 Y0 X1 Y1 [--seconds S] [--recordings N]
                  [--pool N] [--device PATH]...

Prints one JSON line per frame: {"rec", "n", "buf", "t", "marker",
"mismatch", "samples"}. `marker` counts sampled pixels still the marker
colour, so never painted; `mismatch` counts sampled pixels outside the
rectangle X0 Y0 X1 Y1 (screen pixels, the part expected to change) that
differ from REFERENCE, a shot of the same output. The recordings run back
to back, each on a pool of fresh buffers, as when a share stops and a new
one starts at once. Needs nothing beyond python3 and libgbm."""

import argparse
import array
import ctypes
import json
import os
import socket
import struct
import sys
import time

FORMAT_XRGB8888 = 0x34325258
MOD_LINEAR = 0
MOD_INVALID = 0x00FFFFFFFFFFFFFF
GBM_BO_USE_RENDERING = 1 << 2
GBM_BO_USE_LINEAR = 1 << 4
GBM_BO_TRANSFER_READ = 1
GBM_BO_TRANSFER_WRITE = 2
# Bytes of one pixel in memory, B G R X: a magenta no frame has.
MARKER = bytes((0xFF, 0x00, 0xFF, 0xFF))
# Every STEP-th pixel each way is sampled, and fewer on a wide output, so
# the check keeps up with the frames.
STEP = 8
TOLERANCE = 16
# copy_with_damage waits for the screen to change: a frame this late means
# nothing on it does, and the recording ends there.
STALL = 5


class Gbm:
    def __init__(self, path):
        lib = ctypes.CDLL("libgbm.so.1")
        p, u32 = ctypes.c_void_p, ctypes.c_uint32
        lib.gbm_create_device.restype, lib.gbm_create_device.argtypes = p, [ctypes.c_int]
        lib.gbm_bo_create.restype, lib.gbm_bo_create.argtypes = p, [p, u32, u32, u32, u32]
        lib.gbm_bo_get_fd.restype, lib.gbm_bo_get_fd.argtypes = ctypes.c_int, [p]
        lib.gbm_bo_get_stride.restype, lib.gbm_bo_get_stride.argtypes = u32, [p]
        lib.gbm_bo_get_offset.restype, lib.gbm_bo_get_offset.argtypes = u32, [p, ctypes.c_int]
        lib.gbm_bo_get_modifier.restype, lib.gbm_bo_get_modifier.argtypes = ctypes.c_uint64, [p]
        lib.gbm_bo_map.restype = p
        lib.gbm_bo_map.argtypes = [p, u32, u32, u32, u32, u32, ctypes.POINTER(u32), ctypes.POINTER(p)]
        lib.gbm_bo_unmap.argtypes = [p, p]
        lib.gbm_bo_destroy.argtypes = [p]
        self.lib = lib
        self.fd = os.open(path, os.O_RDWR | os.O_CLOEXEC)
        self.device = lib.gbm_create_device(self.fd)
        if not self.device:
            raise RuntimeError(f"gbm_create_device({path}) failed")

    def create(self, width, height, fourcc):
        for flags in (GBM_BO_USE_RENDERING | GBM_BO_USE_LINEAR, GBM_BO_USE_LINEAR, GBM_BO_USE_RENDERING):
            bo = self.lib.gbm_bo_create(self.device, width, height, fourcc, flags)
            if bo:
                return bo, bool(flags & GBM_BO_USE_LINEAR)
        raise RuntimeError(f"gbm_bo_create {width}x{height} {fourcc:#x} failed")

    def mapped(self, bo, width, height, flags):
        stride, data = ctypes.c_uint32(), ctypes.c_void_p()
        address = self.lib.gbm_bo_map(bo, 0, 0, width, height, flags,
                                      ctypes.byref(stride), ctypes.byref(data))
        if not address:
            raise RuntimeError("gbm_bo_map failed")
        return address, stride.value, data


def allocator(paths):
    """The first of `paths` GBM can make a linear buffer on."""
    for path in paths:
        try:
            gbm = Gbm(path)
            bo, _ = gbm.create(64, 64, FORMAT_XRGB8888)
        except (OSError, RuntimeError):
            continue
        gbm.lib.gbm_bo_destroy(bo)
        return gbm
    raise RuntimeError(f"no GBM buffer on any of {paths}")


class Wayland:
    def __init__(self):
        path = os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ.get("WAYLAND_DISPLAY", "wayland-0"))
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(path)
        self.next_id = 2
        self.handlers = {}
        self.buffer = b""

    def new_id(self, handler=None):
        oid = self.next_id
        self.next_id += 1
        self.handlers[oid] = handler or (lambda opcode, body: None)
        return oid

    def send(self, oid, opcode, body=b"", fd=None):
        data = struct.pack("<II", oid, (8 + len(body)) << 16 | opcode) + body
        if fd is None:
            self.sock.sendall(data)
        else:
            self.sock.sendmsg([data], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [fd]))])

    def dispatch(self, deadline=None):
        self.sock.settimeout(None if deadline is None else max(0.001, deadline - time.monotonic()))
        data, ancillary, _, _ = self.sock.recvmsg(1 << 16, socket.CMSG_SPACE(16 * 4))
        if not data:
            raise RuntimeError("the compositor closed the connection")
        for level, kind, fds in ancillary:
            if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
                for fd in array.array("i", fds[:len(fds) - len(fds) % 4]):
                    os.close(fd)
        self.buffer += data
        while len(self.buffer) >= 8:
            oid, word = struct.unpack_from("<II", self.buffer)
            size = word >> 16
            if len(self.buffer) < size:
                break
            body, self.buffer = self.buffer[8:size], self.buffer[size:]
            if oid == 1 and word & 0xFFFF == 0:
                _, code = struct.unpack_from("<II", body)
                raise RuntimeError(f"protocol error {code}: {string(body, 8)[0]}")
            self.handlers.get(oid, lambda opcode, body: None)(word & 0xFFFF, body)

    def roundtrip(self):
        done = []
        callback = self.new_id(lambda opcode, body: done.append(True))
        self.send(1, 0, u32(callback))
        while not done:
            self.dispatch()


def u32(*values):
    return struct.pack(f"<{len(values)}I", *values)


def text(value):
    raw = value.encode() + b"\0"
    return u32(len(raw)) + raw + b"\0" * (-len(raw) % 4)


def string(body, at):
    (length,) = struct.unpack_from("<I", body, at)
    return body[at + 4:at + 4 + length - 1].decode(), at + 4 + length + (-length % 4)


def read_ppm(path):
    with open(path, "rb") as f:
        data = f.read()
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        end = pos
        while not data[end:end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    return int(fields[1]), int(fields[2]), data[pos + 1:]


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("output")
    parser.add_argument("reference")
    parser.add_argument("rect", type=int, nargs=4)
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--recordings", type=int, default=2)
    parser.add_argument("--pool", type=int, default=3)
    parser.add_argument("--device", action="append",
                        help="DRM node to allocate on; by default the first render node, then "
                             "the first card, which a GPU without a render node's allocator needs")
    args = parser.parse_args()

    ref_w, ref_h, ref = read_ppm(args.reference)
    x0, y0, x1, y1 = args.rect
    gbm = allocator(args.device or ["/dev/dri/renderD128", "/dev/dri/card0"])
    wl = Wayland()
    offered = []
    registry = wl.new_id(lambda opcode, body: opcode == 0 and offered.append(
        (struct.unpack_from("<I", body)[0], string(body, 4)[0])))
    wl.send(1, 1, u32(registry))
    wl.roundtrip()
    interfaces = {interface: name for name, interface in offered}
    for needed in ("zwlr_screencopy_manager_v1", "zwp_linux_dmabuf_v1"):
        if needed not in interfaces:
            raise RuntimeError(f"the compositor offers no {needed}")

    def bind(name, interface, version, handler=None):
        oid = wl.new_id(handler)
        wl.send(registry, 0, u32(name) + text(interface) + u32(version, oid))
        return oid

    modifiers = {}

    def on_dmabuf(opcode, body):
        if opcode == 1:
            fourcc, hi, lo = struct.unpack_from("<III", body)
            modifiers.setdefault(fourcc, set()).add(hi << 32 | lo)

    dmabuf = bind(interfaces["zwp_linux_dmabuf_v1"], "zwp_linux_dmabuf_v1", 3, on_dmabuf)
    manager = bind(interfaces["zwlr_screencopy_manager_v1"], "zwlr_screencopy_manager_v1", 3)
    names = {}
    for name, interface in offered:
        if interface == "wl_output":
            # Version 4 for the name event; the handler needs the id bind gives.
            oid = wl.next_id
            bind(name, "wl_output", 4, lambda opcode, body, oid=oid: (
                opcode == 4 and names.setdefault(string(body, 0)[0], oid)))
    wl.roundtrip()
    if args.output not in names:
        raise RuntimeError(f"no output {args.output}: {sorted(names)}")
    output = names[args.output]

    start = time.monotonic()
    for recording in range(args.recordings):
        pool = []
        frames = 0
        began = time.monotonic()
        while time.monotonic() - began < args.seconds:
            offer = {}

            def on_frame(opcode, body, offer=offer):
                if opcode == 5:
                    offer["dmabuf"] = struct.unpack_from("<III", body)
                elif opcode == 6:
                    offer["done"] = True
                elif opcode == 1:
                    offer["y_invert"] = bool(struct.unpack_from("<I", body)[0] & 1)
                elif opcode == 2:
                    offer["ready"] = True
                elif opcode == 3:
                    offer["failed"] = True

            frame = wl.new_id(on_frame)
            wl.send(manager, 0, u32(frame, 0, output))
            deadline = time.monotonic() + STALL
            while "done" not in offer:
                wl.dispatch(deadline)
            if "dmabuf" not in offer:
                raise RuntimeError("the compositor offers no dmabuf for this output")
            fourcc, width, height = offer["dmabuf"]
            if not pool:
                for _ in range(args.pool):
                    bo, linear = gbm.create(width, height, fourcc)
                    address, stride, data = gbm.mapped(bo, width, height, GBM_BO_TRANSFER_WRITE)
                    ctypes.memmove(address, MARKER * (stride // 4 * height), stride * height)
                    gbm.lib.gbm_bo_unmap(bo, data)
                    modifier = gbm.lib.gbm_bo_get_modifier(bo)
                    if modifier == MOD_INVALID and linear and MOD_LINEAR in modifiers.get(fourcc, ()):
                        modifier = MOD_LINEAR
                    fd = gbm.lib.gbm_bo_get_fd(bo)
                    params = wl.new_id()
                    wl.send(dmabuf, 1, u32(params))
                    wl.send(params, 1, u32(0, gbm.lib.gbm_bo_get_offset(bo, 0), gbm.lib.gbm_bo_get_stride(bo),
                                           modifier >> 32, modifier & 0xFFFFFFFF), fd=fd)
                    os.close(fd)
                    buffer = wl.new_id()
                    wl.send(params, 3, u32(buffer, width, height, fourcc, 0))
                    wl.send(params, 0)
                    pool.append((bo, buffer))
                wl.roundtrip()
            slot = frames % len(pool)
            bo, buffer = pool[slot]
            wl.send(frame, 2, u32(buffer))
            deadline = time.monotonic() + STALL
            try:
                while "ready" not in offer and "failed" not in offer:
                    wl.dispatch(deadline)
            except TimeoutError:
                wl.send(frame, 1)
                print(json.dumps({"rec": recording, "n": frames, "buf": slot,
                                  "t": round(time.monotonic() - start, 4), "stalled": True}), flush=True)
                break
            stamp = time.monotonic()
            wl.send(frame, 1)
            if "failed" in offer:
                print(json.dumps({"rec": recording, "n": frames, "buf": slot, "t": stamp - start,
                                  "failed": True}), flush=True)
                frames += 1
                continue
            address, stride, data = gbm.mapped(bo, width, height, GBM_BO_TRANSFER_READ)
            marker = mismatch = samples = 0
            step = max(STEP, width // 240)
            for y in range(step // 2, min(height, ref_h), step):
                stored = height - 1 - y if offer.get("y_invert") else y
                row = ctypes.string_at(address + stored * stride, width * 4)
                ref_row = ref[y * ref_w * 3:(y + 1) * ref_w * 3]
                for x in range(step // 2, min(width, ref_w), step):
                    pixel = row[x * 4:x * 4 + 4]
                    if pixel[:3] == MARKER[:3]:
                        marker += 1
                    if x0 <= x < x1 and y0 <= y < y1:
                        continue
                    samples += 1
                    r, g, b = ref_row[x * 3:x * 3 + 3]
                    if (abs(pixel[2] - r) > TOLERANCE or abs(pixel[1] - g) > TOLERANCE
                            or abs(pixel[0] - b) > TOLERANCE):
                        mismatch += 1
            gbm.lib.gbm_bo_unmap(bo, data)
            print(json.dumps({"rec": recording, "n": frames, "buf": slot, "t": round(stamp - start, 4),
                              "marker": marker, "mismatch": mismatch, "samples": samples}), flush=True)
            frames += 1
        for bo, buffer in pool:
            wl.send(buffer, 0)
            gbm.lib.gbm_bo_destroy(bo)
        wl.roundtrip()


if __name__ == "__main__":
    sys.exit(main())

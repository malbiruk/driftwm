#!/usr/bin/env python3
"""Record the first output as wf-recorder does, with wlr-screencopy
`copy_with_damage`: each picture is asked for once the one before is done, and
comes when the screen shows something new.

    recorder.py GO LAST.ppm [--seconds S]

Takes one picture and prints "recording", then asks for no other until the
file GO exists: a recorder whose encoder is that far behind, so that a scenario
can finish a change on the screen before the next request. From there on it
takes every picture for S seconds, writes the last one to LAST.ppm and prints
"pictures N". Needs nothing beyond python3."""

import argparse
import mmap
import os
import struct
import time

from screencopy import Wayland, string, text, u32

# wl_output transforms: as it is, and upside down, as a nested driftwm draws.
NORMAL, FLIPPED_180 = 0, 6


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("go")
    parser.add_argument("last")
    parser.add_argument("--seconds", type=float, default=3)
    args = parser.parse_args()

    wl = Wayland()
    names = {}

    def on_global(opcode, body):
        if opcode == 0:
            names.setdefault(string(body, 4)[0], struct.unpack_from("<I", body)[0])

    registry = wl.new_id(on_global)
    wl.send(1, 1, u32(registry))
    wl.roundtrip()

    def bind(interface, version, handler=None):
        oid = wl.new_id(handler)
        wl.send(registry, 0, u32(names[interface]) + text(interface) + u32(version, oid))
        return oid

    target = {}

    def on_output(opcode, body):
        if opcode == 0:
            # Five numbers, then the maker's and the model's name.
            _, at = string(body, 20)
            _, at = string(body, at)
            (target["transform"],) = struct.unpack_from("<I", body, at)

    shm, output = bind("wl_shm", 1), bind("wl_output", 1, on_output)
    manager = bind("zwlr_screencopy_manager_v1", 2)
    wl.roundtrip()
    if target["transform"] not in (NORMAL, FLIPPED_180):
        raise RuntimeError(f"a picture with transform {target['transform']} is not turned back")

    def picture(deadline):
        """Whether the next picture came into the buffer by `deadline`."""
        done = []

        def on_frame(opcode, body):
            if opcode == 0:
                fmt, width, height, stride = struct.unpack_from("<IIII", body)
                if "buffer" not in target:
                    size = stride * height
                    fd = os.memfd_create("rig-recorder")
                    os.ftruncate(fd, size)
                    pool, buffer = wl.new_id(), wl.new_id()
                    wl.send(shm, 0, u32(pool, size), fd=fd)
                    wl.send(pool, 0, u32(buffer, 0, width, height, stride, fmt))
                    target.update(buffer=buffer, size=(width, height), pixels=mmap.mmap(fd, size))
                    os.close(fd)
                wl.send(frame, 2, u32(target["buffer"]))
            elif opcode == 2:
                done.append(True)
            elif opcode == 3:
                raise RuntimeError("the compositor failed a frame")

        frame = wl.new_id(on_frame)
        wl.send(manager, 0, u32(frame, 0, output))
        try:
            while not done:
                wl.dispatch(deadline)
        except TimeoutError:
            pass
        wl.send(frame, 1)
        return bool(done)

    if not picture(time.monotonic() + 10):
        raise RuntimeError("no first picture")
    print("recording", flush=True)
    while not os.path.exists(args.go):
        time.sleep(0.02)
    pictures = 1
    end = time.monotonic() + args.seconds
    while picture(end):
        pictures += 1

    # A pixel lies in memory as B G R X.
    pixels = target["pixels"][:]
    rgb = bytearray(len(pixels) // 4 * 3)
    for at in range(3):
        rgb[at::3] = pixels[2 - at::4]
    width, height = target["size"]
    rows = [rgb[at:at + width * 3] for at in range(0, len(rgb), width * 3)]
    if target["transform"] == FLIPPED_180:
        rows.reverse()
    with open(args.last, "wb") as f:
        f.write(b"P6\n%d %d\n255\n" % (width, height) + b"".join(rows))
    print("pictures", pictures, flush=True)


if __name__ == "__main__":
    main()

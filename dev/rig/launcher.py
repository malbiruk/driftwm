#!/usr/bin/env python3
"""A stand-in launcher: an overlay layer surface that asks for the keyboard
exclusively, as fuzzel, bemenu and rofi do, commits once empty, and draws
its first buffer only DRAW_AFTER ms after its configure, as a slow launcher
does. Prints one JSON line per step and per key it receives.

    launcher.py [--draw-after MS] [--seconds S]

Lines: {"t", "step": "first_commit" | "configured" | "first_buffer"} and
{"t", "enter" | "leave"} and {"t", "key": EVDEV_CODE, "pressed": BOOL}, with
`t` on CLOCK_MONOTONIC. Exits after S seconds. Needs nothing beyond python3."""

import argparse
import json
import mmap
import os
import struct
import time

from screencopy import Wayland, string, text, u32

WIDTH, HEIGHT = 400, 120
SHM_XRGB8888 = 1
OVERLAY = 3
EXCLUSIVE = 1


def emit(**fields):
    print(json.dumps({"t": time.monotonic(), **fields}), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--draw-after", type=float, default=400)
    parser.add_argument("--seconds", type=float, default=3)
    args = parser.parse_args()

    wl = Wayland()
    offered = {}

    def on_global(opcode, body):
        if opcode == 0:
            (name,) = struct.unpack_from("<I", body)
            interface, at = string(body, 4)
            (version,) = struct.unpack_from("<I", body, at)
            offered[interface] = (name, version)

    registry = wl.new_id(on_global)
    wl.send(1, 1, u32(registry))
    wl.roundtrip()

    def bind(interface, version, handler=None):
        name, offered_version = offered[interface]
        oid = wl.new_id(handler)
        wl.send(registry, 0, u32(name) + text(interface) + u32(min(version, offered_version), oid))
        return oid

    def on_keyboard(opcode, body):
        if opcode == 1:
            emit(enter=True)
        elif opcode == 2:
            emit(leave=True)
        elif opcode == 3:
            _, _, key, state = struct.unpack_from("<IIII", body)
            emit(key=key, pressed=state == 1)

    compositor = bind("wl_compositor", 4)
    shm = bind("wl_shm", 1)
    layer_shell = bind("zwlr_layer_shell_v1", 4)
    seat = bind("wl_seat", 5)
    keyboard = wl.new_id(on_keyboard)
    wl.send(seat, 1, u32(keyboard))

    configured = []

    def on_layer(opcode, body):
        if opcode == 0:
            configured.append(struct.unpack_from("<I", body)[0])

    surface = wl.new_id()
    wl.send(compositor, 0, u32(surface))
    layer = wl.new_id(on_layer)
    wl.send(layer_shell, 0, u32(layer, surface, 0, OVERLAY) + text("rig-launcher"))
    wl.send(layer, 0, u32(WIDTH, HEIGHT))
    wl.send(layer, 4, u32(EXCLUSIVE))
    wl.send(surface, 6)
    emit(step="first_commit")

    while not configured:
        wl.dispatch()
    wl.send(layer, 6, u32(configured[-1]))
    emit(step="configured")

    draw_at = time.monotonic() + args.draw_after / 1000
    while time.monotonic() < draw_at:
        try:
            wl.dispatch(draw_at)
        except TimeoutError:
            break

    size = WIDTH * 4 * HEIGHT
    fd = os.memfd_create("rig-launcher")
    os.ftruncate(fd, size)
    with mmap.mmap(fd, size) as pixels:
        pixels[:] = b"\x40\x20\x20\xff" * (WIDTH * HEIGHT)
    pool = wl.new_id()
    wl.send(shm, 0, u32(pool, size), fd=fd)
    os.close(fd)
    buffer = wl.new_id()
    wl.send(pool, 0, u32(buffer, 0, WIDTH, HEIGHT, WIDTH * 4, SHM_XRGB8888))
    wl.send(surface, 1, u32(buffer, 0, 0))
    wl.send(surface, 2, u32(0, 0, WIDTH, HEIGHT))
    wl.send(surface, 6)
    emit(step="first_buffer")

    end = time.monotonic() + args.seconds
    while time.monotonic() < end:
        try:
            wl.dispatch(end)
        except TimeoutError:
            break


if __name__ == "__main__":
    main()

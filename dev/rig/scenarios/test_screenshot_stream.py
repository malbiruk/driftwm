"""`msg screenshot region` past one band's worth of rows: the PNG has the
asked size, decodes, has each window where it is on the canvas (so the bands
went out in order), lands in a directory it had to create, and leaves no
temp file; the compositor's memory settles back and it keeps answering. A
target that is a directory fails cleanly."""

import json
import struct
import time
import zlib
from operator import add

import pytest

pytestmark = pytest.mark.vm_only("the compositor's memory is read in the guest")

APP = ("--window-size-pixels=500x300",)
COLOURS = ("c02060", "20a0c0")
# The compositor holds two bands of at most 64 MiB of rows, besides the
# render's tiles: what it keeps once a capture is done is a leak.
SETTLED_MIB = 100
WRAP = bytes(range(256)) * 2


def rgba_rows(data, keep):
    """(width, height, {row: RGBA bytes}) of an 8-bit RGBA PNG, unfiltering
    every row but keeping only those in `keep`. A row filtered by "up", what
    a plain area mostly is, unfilters at C speed."""
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos, idat, header, ended = 8, [], None, False
    while pos < len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        kind, body = data[pos + 4:pos + 8], data[pos + 8:pos + 8 + length]
        (crc,) = struct.unpack(">I", data[pos + 8 + length:pos + 12 + length])
        assert zlib.crc32(kind + body) == crc, f"bad CRC in {kind}"
        if kind == b"IHDR":
            header = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat.append(body)
        ended = kind == b"IEND"
        pos += 12 + length
    assert ended, "no IEND"
    width, height, depth, colour, *_ = header
    assert (depth, colour) == (8, 6), header
    stride = width * 4
    raw = zlib.decompress(b"".join(idat))
    assert len(raw) == height * (stride + 1), "the image data is cut short"
    rows, prev = {}, bytes(stride)
    for y in range(height):
        kind, line = raw[y * (stride + 1)], raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)]
        if kind == 2:
            line = bytes(map(WRAP.__getitem__, map(add, line, prev)))
        elif kind != 0:
            out = bytearray(line)
            for i in range(stride):
                a = out[i - 4] if i >= 4 else 0
                b, c = prev[i], prev[i - 4] if i >= 4 else 0
                if kind == 1:
                    out[i] = (out[i] + a) & 255
                elif kind == 3:
                    out[i] = (out[i] + (a + b) // 2) & 255
                else:
                    p = a + b - c
                    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                    out[i] = (out[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
            line = bytes(out)
        if y in keep:
            rows[y] = line
        prev = line
    return width, height, rows


def rss_mib(rig):
    status = rig.sh("cat /proc/$(pgrep -xn driftwm)/status")
    return int(next(line.split()[1] for line in status.splitlines()
                    if line.startswith("VmRSS:"))) / 1024


@pytest.mark.parametrize("size, places", [
    ((1500, 9000), ((0, 4000), (0, -4000))),
    ((6000, 3000), ((-2500, 1000), (2500, -1000))),
], ids=["tall", "wide"])
def test_a_capture_of_several_bands_is_whole_and_in_order(rig, size, places):
    for i, ((x, y), colour) in enumerate(zip(places, COLOURS)):
        window = rig.client(f"rig-{i}", *APP, "-o", rig.foot_background(colour))
        rig.msg("move", "--id", window["id"], "--", x, y)
    rig.settle(rig.windows)
    folder = f"/tmp/rig-shots-{time.monotonic_ns()}"
    target = f"{folder}/new/shot.png"
    width, height = size
    before = rss_mib(rig)

    reply = json.loads(rig.sh(
        f"driftwm msg --json screenshot region 0 0 {width} {height} -o {target}", timeout=120))
    left = rig.sh(f"ls -A {folder}/new").split()
    data = rig.sh_bytes(f"cat {target}")
    time.sleep(3)
    after = rss_mib(rig)

    assert reply["Ok"]["Screenshot"]["width"] == width
    assert reply["Ok"]["Screenshot"]["height"] == height
    assert left == ["shot.png"]
    # Region centre (0, 0), canvas Y up: canvas (x, y) is pixel
    # (width / 2 + x, height / 2 - y).
    pixels = [(width // 2 + x, height // 2 - y) for x, y in places]
    got_w, got_h, rows = rgba_rows(data, {py for _, py in pixels})
    assert (got_w, got_h) == size
    for (px, py), colour in zip(pixels, COLOURS):
        got = rows[py][4 * px:4 * px + 3]
        assert all(abs(a - b) <= 8 for a, b in zip(got, bytes.fromhex(colour))), \
            f"pixel {px},{py} is {got.hex()}, not {colour}"
    assert after - before < SETTLED_MIB, f"RSS {before:.0f} MiB before, {after:.0f} MiB after"
    assert rig.state()["windows"]


def test_a_capture_onto_a_directory_fails_and_leaves_no_temp_file(rig):
    folder = f"/tmp/rig-shots-{time.monotonic_ns()}"
    rig.sh(f"mkdir -p {folder}/taken")

    out = rig.sh(f"driftwm msg screenshot region 0 0 400 400 -o {folder}/taken 2>&1; "
                 "echo status=$?")

    assert "status=0" not in out, out
    assert rig.sh(f"ls -A {folder}").split() == ["taken"]
    assert rig.sh(f"ls -A {folder}/taken") == ""
    assert "Ok" in rig.sh("driftwm msg --json state")

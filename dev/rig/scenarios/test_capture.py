from collections import Counter

import pytest

pytestmark = pytest.mark.vm_only("compares QEMU's own screenshot with grim's: real hardware has "
                                 "no screenshot from outside")

CORNER = 64


def read_ppm(data):
    """(width, height, RGB bytes) of a binary PPM; the standard library has
    no PNG reader, so both captures are taken as PPM."""
    fields, pos = [], 0
    while len(fields) < 4:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            pos = data.index(b"\n", pos)
            continue
        end = pos
        while not data[end:end + 1].isspace():
            end += 1
        fields.append(data[pos:end])
        pos = end
    magic, width, height, maxval = fields[0], int(fields[1]), int(fields[2]), int(fields[3])
    assert magic == b"P6" and maxval == 255, (magic, maxval)
    pixels = data[pos + 1:pos + 1 + width * height * 3]
    assert len(pixels) == width * height * 3
    return width, height, pixels


def test_the_outside_screenshot_and_a_grim_of_the_same_frame_agree(rig):
    # A saturated background, so swapped colour channels show.
    rig.client("rig-capture", "-o", rig.foot_background("c02060"))
    # The cursor parks in the bottom-right corner, which is left out: one
    # capture may draw it and the other not.
    rig.inp("goto 1919 1079")
    # A grim before the view changes: one that hands back an old buffer
    # then disagrees with the outside screenshot.
    rig.sh_bytes("grim -t ppm -o Virtual-1 - > /dev/null")
    camera = rig.camera()
    rig.msg("camera", "--", camera[0] + 300, camera[1] - 200)
    rig.settle(rig.state)

    outside = read_ppm(rig.shot("capture-outside.ppm").read_bytes())
    inside_bytes = rig.sh_bytes("grim -t ppm -o Virtual-1 -")
    (rig.artifacts / "capture-grim.ppm").write_bytes(inside_bytes)
    inside = read_ppm(inside_bytes)

    assert outside[:2] == inside[:2] == (1920, 1080)
    width, height, a = outside
    b = inside[2]
    # Two blank frames would agree too: the window and the background must
    # be in the picture.
    colours = Counter(a[i:i + 3] for i in range(0, len(a), 3 * 31))
    top_share = colours.most_common(1)[0][1] / sum(colours.values())
    assert len(colours) >= 3 and top_share < 0.95, f"the frame is nearly flat: {colours}"
    differing = 0
    for y in range(height):
        row = y * width * 3
        last = width - CORNER if y >= height - CORNER else width
        for i in range(row, row + last * 3, 3):
            if (abs(a[i] - b[i]) > 2 or abs(a[i + 1] - b[i + 1]) > 2
                    or abs(a[i + 2] - b[i + 2]) > 2):
                differing += 1
    assert differing <= 0.001 * width * height, f"{differing} pixels differ"

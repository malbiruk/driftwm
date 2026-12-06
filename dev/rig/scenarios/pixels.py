"""Pixels for the scenarios, standard library only: grim's
binary PPM in, a PNG out for the textured shaders, colour comparisons, and
the error bar's signature."""

import struct
import zlib
from collections import Counter

# src/render/error_bar.rs, in logical px: an 11 px line of text between two
# 6 px paddings, inset 12 px from the left edge.
ERROR_BAR_HEIGHT = 23
ERROR_BAR_PAD_X = 12
# How far into the bar the check reads text, in logical px: about twenty
# characters of the message.
ERROR_BAR_TEXT_SPAN = 150
# Text lights well over half the columns it spans; the dot grid's dots, the
# only light pixels its black field has, about one in twenty-five.
ERROR_BAR_TEXT_DENSITY = 0.25
BLACK = 3


class Image:
    def __init__(self, width, height, data):
        self.width, self.height, self.data = width, height, data

    def pixel(self, x, y):
        i = (y * self.width + x) * 3
        return tuple(self.data[i:i + 3])

    def row(self, y, start=0, end=None):
        end = self.width if end is None else end
        return self.data[(y * self.width + start) * 3:(y * self.width + end) * 3]


def read_ppm(data):
    """A binary PPM (P6, 8 bits per channel), as grim -t ppm writes it."""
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
    assert len(pixels) == width * height * 3, "the PPM is shorter than its header says"
    return Image(width, height, pixels)


def png(width, height, pixel):
    """An 8-bit RGB PNG whose pixel (x, y) is pixel(x, y)."""
    raw = b"".join(b"\x00" + bytes(c for x in range(width) for c in pixel(x, y))
                   for y in range(height))

    def chunk(kind, body):
        return (struct.pack(">I", len(body)) + kind + body
                + struct.pack(">I", zlib.crc32(kind + body) & 0xFFFFFFFF))

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def rgb(hex_colour):
    return tuple(bytes.fromhex(hex_colour))


def near(a, b, tolerance=8):
    return all(abs(x - y) <= tolerance for x, y in zip(a, b))


def samples(image, step=4):
    for y in range(0, image.height, step):
        row = image.row(y)
        for i in range(0, len(row), 3 * step):
            yield row[i:i + 3]


def share(image, colour, tolerance=8, step=4):
    """The fraction of pixels near `colour`, read on a grid `step` px apart."""
    taken = matched = 0
    for p in samples(image, step):
        taken += 1
        matched += near(p, colour, tolerance)
    return matched / taken


def changed(a, b, tolerance=2, step=4):
    """The fraction of pixels that differ between two shots of one size."""
    assert (a.width, a.height) == (b.width, b.height)
    taken = moved = 0
    for p, q in zip(samples(a, step), samples(b, step)):
        taken += 1
        moved += not near(p, q, tolerance)
    return moved / taken


def mismatch(reference, image, tolerance=8, step=2):
    """How much of what `reference` draws `image` fails to repeat: of the
    pixels where either shot leaves the reference's commonest colour, read
    on a grid `step` px apart, the share where the two differ by more than
    `tolerance`. Against a sparse pattern like the dot grid a blank frame
    scores 1, not the pattern's sliver of the screen."""
    assert (reference.width, reference.height) == (image.width, image.height)
    ground = Counter(samples(reference)).most_common(1)[0][0]
    drawn = missed = 0
    for p, q in zip(samples(reference, step), samples(image, step)):
        if p == ground and q == ground:
            continue
        drawn += 1
        missed += not near(p, q, tolerance)
    return missed / drawn if drawn else 0.0


def strays(a, b, boxes, tolerance=8, enough=None):
    """Pixels outside every (x0, y0, x1, y1) box where two shots of one size
    differ by more than `tolerance` in a channel; counting stops at
    `enough`."""
    assert (a.width, a.height) == (b.width, b.height)
    count = 0
    for y in range(a.height):
        row_a, row_b = a.row(y), b.row(y)
        if row_a == row_b:
            continue
        hidden = [(x0, x1) for x0, y0, x1, y1 in boxes if y0 <= y < y1]
        for x in range(a.width):
            if any(x0 <= x < x1 for x0, x1 in hidden):
                continue
            count += not near(row_a[3 * x:3 * x + 3], row_b[3 * x:3 * x + 3], tolerance)
        if enough is not None and count >= enough:
            break
    return count


def off_dominant(image, enough=None):
    """How many pixels differ from the most common colour; counting stops at
    `enough`. A blank frame, one colour everywhere, gives 0."""
    dominant = Counter(samples(image)).most_common(1)[0][0]
    uniform = dominant * image.width
    count = 0
    for y in range(image.height):
        row = image.row(y)
        if row == uniform:
            continue
        count += sum(row[i:i + 3] != dominant for i in range(0, len(row), 3))
        if enough is not None and count >= enough:
            break
    return count


def to_screen(output, point, scale):
    """The shot's pixel for canvas `point` (Y up) on `output`, an entry of
    the state's `outputs`, whose camera is the view's centre. `scale` is shot
    pixels per logical pixel."""
    (cx, cy), zoom, (width, height) = output["camera"], output["zoom"], output["size"]
    return (int((width / 2 + (point[0] - cx) * zoom) * scale),
            int((height / 2 - (point[1] - cy) * zoom) * scale))


def is_text(p):
    return min(p) >= 140 and max(p) - min(p) <= 40


def error_bar(image, scale):
    """(found, why): whether the bottom of the shot is the error bar, an
    opaque black strip with light text from its left inset on. The fallback
    a failed shader leaves, the dot grid, is black with white dots, so black
    rows alone prove nothing: the text decides."""
    width, height = image.width, image.height
    top = height - round(ERROR_BAR_HEIGHT * scale)
    # Two logical rows at each edge of the bar lie clear of the text; the
    # bar's top row may blend into what is above it.
    pad = max(1, round(2 * scale))
    for y in [*range(top + 1, top + 1 + pad), *range(height - pad, height)]:
        if max(image.row(y)) > BLACK:
            return False, f"row {y} of the bottom strip is not black"
    # Two columns short of the inset: a glyph's bearing may reach into it.
    inset = int(ERROR_BAR_PAD_X * scale) - 2
    for y in range(top + 1, height):
        if inset > 0 and max(image.row(y, 0, inset)) > BLACK:
            return False, f"row {y} is not black left of the text inset"
    start = inset + 1
    end = min(width, start + round(ERROR_BAR_TEXT_SPAN * scale))
    lit = sum(any(is_text(image.pixel(x, y)) for y in range(top + 1, height))
              for x in range(start, end))
    density = lit / max(1, end - start)
    if density < ERROR_BAR_TEXT_DENSITY:
        return False, f"light text in {density:.0%} of the columns after the inset"
    return True, f"black strip with light text in {density:.0%} of the columns after the inset"

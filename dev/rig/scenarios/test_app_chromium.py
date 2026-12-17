"""Chromium on a local page (dev/rig/page.html) that reports through its
title, so `msg state` says what the page saw: picture-in-picture, whose window
names an empty app_id, the place of a <select>'s menu, and the way back from
fit and fullscreen."""

import re

import pytest
import realapps
from apps import screen_rect
from conftest import WaitTimeout

pytestmark = realapps.MARKS

PIP_TITLE = "Picture in picture"
MENU_PLACED = r"xdg_popup#[0-9]+\.configure"
PAGE_COLOUR = (0x20, 0x40, 0x60)
# page.html's layout, in CSS pixels from the page's corner.
PIP, FULLSCREEN, CHOICE = (190, 70), (190, 170), (190, 270)


class Page:
    def __init__(self, rig):
        self.rig = rig
        self.app = realapps.App(rig, "chromium").start(
            "chromium", "--no-first-run", "--no-default-browser-check",
            "--password-store=basic", "--disable-background-networking",
            "--disable-component-update", "--disable-sync", "--app=file:///mnt/rig/page.html")
        first = rig.wait_for(self._find, "the page's window", 40, error=WaitTimeout)
        self.id = first["id"]
        rig.settle(self.window, error=WaitTimeout)

    def _find(self):
        state = self.rig.state()
        return next((w for w in state["windows"] + state["fullscreen"] if "inner=" in w["title"]),
                    None)

    def window(self):
        return self.rig.window(self.id)

    def said(self, key):
        window = self._find()
        return window and dict(re.findall(r"(\w+)=(\S*)", window["title"]))[key]

    def wait_said(self, key, value, **kwargs):
        self.rig.wait_for(lambda: self.said(key) == value, f"the page saying {key}={value}",
                          **kwargs)

    def title_bar(self):
        """driftwm's title bar: the part of the frame the page does not fill."""
        return self.window()["size"][1] - int(self.said("inner").split("x")[1])

    def aim(self, x, y):
        """goto-window arguments for a point of the page."""
        width, height = self.window()["size"]
        return f"goto-window {self.id} {x / width} {(self.title_bar() + y) / height}"


@pytest.fixture
def page(rig):
    return Page(rig)


def test_picture_in_picture_is_a_window_like_any_other(rig, page):
    rig.inp(f"{page.aim(*PIP)} , click left")
    page.wait_said("pip", "on", error=WaitTimeout)

    pip = rig.wait_for(lambda: next((w for w in rig.windows() if w["title"] == PIP_TITLE), None),
                       "the picture-in-picture window in the state")
    if pip["app_id"]:
        pytest.fail(f"setup: picture-in-picture now names an app_id, {pip['app_id']!r}: this "
                    "scenario is about a window with an empty one")
    pip = rig.settle(lambda: rig.window(pip["id"]))
    rig.msg("move", "--id", pip["id"], "--", 700, 300)
    rig.wait_for(lambda: rig.window(pip["id"])["position"] == [700, 300], "the window moved")
    rig.msg("close", "--id", pip["id"])

    page.wait_said("pip", "off")
    rig.wait_for(lambda: [w["id"] for w in rig.windows()] == [page.id], "the page's window alone")
    page.app.assert_no_protocol_error()


@pytest.mark.parametrize("zoom", [1, 0.75])
def test_a_menu_opens_where_it_was_placed_and_takes_a_click(rig, page, zoom):
    rig.msg("zoom", zoom)
    rig.settle(rig.zoom)
    rig.inp(f"{page.aim(*CHOICE)} , click left")
    page.app.wait_line(MENU_PLACED, "the menu's place")
    placed = rig.settle(lambda: page.app.lines(MENU_PLACED))[-1]
    x, y, width, height = map(int, re.search(r"configure\(([-0-9, ]+)\)", placed)[1].split(","))
    left, top, _, _ = screen_rect(rig, page.window())
    top += page.title_bar() * zoom
    inside = [(x + dx, y + dy) for dx in (6, width - 6) for dy in (6, height - 6)]
    beside = [(x - 6, y + height / 2), (x + width + 6, y + height / 2),
              (x + width / 2, y + height + 6)]

    def colours(points):
        shot = rig.grab("menu")
        return [shot.pixel(round(left + dx * zoom), round(top + dy * zoom)) for dx, dy in points]

    rig.wait_for(lambda: PAGE_COLOUR not in colours(inside), f"the menu drawn at {placed}")
    assert colours(beside) == [PAGE_COLOUR] * 3, f"the menu is drawn past {placed}"

    # Five entries of one height: the middle one is "two".
    rig.inp(f"{page.aim(x + width / 2, y + height / 2)} , click left")

    page.wait_said("choice", "two")
    page.app.assert_no_protocol_error()


def test_fullscreen_from_the_page_then_the_smoke_round(rig, page):
    before, inner = page.window(), page.said("inner")
    output = rig.state()["outputs"][0]["size"]
    rig.inp(f"{page.aim(*FULLSCREEN)} , click left")
    page.wait_said("full", "on")
    page.wait_said("inner", "x".join(map(str, output)))
    assert [w["id"] for w in rig.state()["fullscreen"]] == [page.id]

    rig.inp("goto {} {} , click left".format(*FULLSCREEN))

    page.wait_said("full", "off")
    page.wait_said("inner", inner)
    after = rig.settle(page.window)
    assert (after["position"], after["size"]) == (before["position"], before["size"])

    def typed(text):
        clicks = int(page.said("clicks"))
        rig.inp(f"{page.aim(600, 500)} , click left")
        page.wait_said("clicks", str(clicks + 1))
        realapps.type_text(rig, text)
        page.wait_said("typed", text)

    realapps.smoke(rig, page.id, typed)
    page.app.assert_no_protocol_error()

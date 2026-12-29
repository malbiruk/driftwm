"""Chromium on a local page (dev/rig/page.html) that reports through its
title, so `msg state` says what the page saw: picture-in-picture, whose window
names an empty app_id, the place of a <select>'s menu, the way back from
fit and fullscreen, and which requests for the focus a window rule refuses."""

import json
import re
import time

import pytest
import realapps
from apps import screen_rect
from conftest import WaitTimeout
from test_app_noctalia import CONFIG as NOCTALIA

pytestmark = realapps.MARKS

PIP_TITLE = "Picture in picture"
MENU_PLACED = r"xdg_popup#[0-9]+\.configure"
PAGE_COLOUR = (0x20, 0x40, 0x60)
# page.html's layout, in CSS pixels from the page's corner.
PIP, FULLSCREEN, CHOICE, NOTE = (190, 70), (190, 170), (190, 270), (550, 270)
EMPTY = (600, 500)
# How long after it opened a window's own app can't call the focus to it.
ARRIVAL = 10
ASKED = r"xdg_activation_v1#[0-9]+\.activate\("
REFUSED = pytest.mark.config({"window_rules": [{"app_id": "chrom*", "focus_on_request": False}]})
# A file has no notifications, and nobody is there to allow them.
SITE = "http://127.0.0.1:8000"
MAY_NOTIFY = {".config/chromium/Default/Preferences": json.dumps({"profile": {"content_settings": {
    "exceptions": {"notifications": {f"{SITE},*": {"setting": 1}}}}}})}
# noctalia's own layout.
TOAST = (1700, 75)


class Page:
    def __init__(self, rig, *flags, url="file:///mnt/rig/page.html", files=None):
        self.rig = rig
        self.app = realapps.App(rig, "chromium", files).start(
            "chromium", "--no-first-run", "--no-default-browser-check",
            "--password-store=basic", "--disable-background-networking",
            "--disable-component-update", "--disable-sync", *flags, f"--app={url}")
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


def far_terminal(rig):
    """A terminal so far from the page that no view shows both."""
    work = rig.client("rig-work")["id"]
    rig.msg("move", "--id", work, "--", 6000, 3000)
    return work


def go_to(rig, wid):
    """The user goes to the window. Returns where the view is then."""
    rig.msg("focus", "--id", wid)
    rig.wait_for(lambda: rig.window(wid)["is_focused"], f"window {wid} focused", error=WaitTimeout)
    return rig.settle(rig.camera)


@pytest.mark.parametrize("followed", [True, pytest.param(False, marks=REFUSED)])
def test_a_page_that_a_program_brings_to_the_front(rig, followed):
    page = Page(rig, "--remote-debugging-port=9222")
    time.sleep(ARRIVAL)
    work = far_terminal(rig)
    go_to(rig, page.id)
    # Its request counts only once it can name some input of the user.
    rig.inp(f"{page.aim(*EMPTY)} , click left")
    page.wait_said("clicks", "1", error=WaitTimeout)
    view = go_to(rig, work)
    asked = len(page.app.lines(ASKED))

    rig.sh("cd /tmp; port=http://127.0.0.1:9222/json; curl -sf $port/activate/"
           "$(curl -sf $port/list | jq -r 'map(select(.type == \"page\"))[0].id')")

    rig.wait_for(lambda: len(page.app.lines(ASKED)) > asked, "Chromium asking for the focus",
                 error=WaitTimeout)
    after = rig.settle(rig.camera)
    assert rig.window(page.id if followed else work)["is_focused"]
    assert (after != view) == followed, f"the view went from {view} to {after}"


@REFUSED
def test_a_click_on_the_pages_notification_goes_to_it_with_the_rule_too(rig):
    realapps.App(rig, "noctalia", {".config/noctalia/config.toml": NOCTALIA}).start("noctalia")
    realapps.wait_layer(rig, "noctalia-bar-main")
    rig.spawn(["timeout", "120", "python3", "-m", "http.server", "8000", "--bind", "127.0.0.1",
               "--directory", "/mnt/rig"])
    rig.wait_for(lambda: rig.sh(f"curl -sf {SITE}/page.html || true"), "the web server",
                 error=WaitTimeout)
    page = Page(rig, url=f"{SITE}/page.html", files=MAY_NOTIFY)
    work = far_terminal(rig)
    go_to(rig, page.id)
    rig.inp(f"{page.aim(*NOTE)} , click left")
    page.wait_said("note", "shown", error=WaitTimeout)
    go_to(rig, work)
    realapps.wait_layer(rig, "noctalia-notification")
    rig.settle(lambda: rig.grab("toast").pixel(*TOAST))

    rig.inp("goto {} {} , click left".format(*TOAST))

    page.wait_said("note", "clicked", error=WaitTimeout)
    rig.wait_for(lambda: rig.window(page.id)["is_focused"], "the page focused")
    page.app.assert_no_protocol_error()

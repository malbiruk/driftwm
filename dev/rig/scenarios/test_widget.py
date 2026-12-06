"""A `widget = "movable"` window: every hand route moves or resizes it, and
it snaps to another movable widget but never to a window."""

import pytest
from apps import screen_rect, title_bar

GAP = 12
WIDGETS = {
    "window_rules": [
        {"app_id": "rig-widget*", "widget": "movable", "decoration": "server"},
        {"app_id": "rig-fixed", "widget": True, "decoration": "server"},
    ],
    "keybindings": {"mod+shift+l": "nudge-window right"},
    "gestures": {"on-window": {"3-finger-swipe": "move-window"}},
}


def widget(rig, app_id="rig-widget"):
    rig.sh(f"setsid -f foot --app-id {app_id} >/dev/null 2>&1")
    return rig.wait_window(app_id=app_id)


def moved(rig, window):
    after = rig.settle(lambda: rig.window(window["id"]))
    return [a - b for a, b in zip(after["position"], window["position"])], after


@pytest.mark.config(WIDGETS)
def test_a_title_bar_drag_and_an_alt_drag_move_a_movable_widget(rig):
    w = widget(rig)
    x, y = title_bar(rig, w)

    rig.inp(f"goto {x} {y} , down left , move 80 40 --steps 10 --ms 200 , sleep 0.1 , up left")
    (dx, dy), w = moved(rig, w)
    assert abs(dx) > 40 and abs(dy) > 20 and dx > 0 > dy

    rig.inp(f"goto-window {w['id']} , key-down leftalt , down left , "
            "move -80 -40 --steps 10 --ms 200 , sleep 0.1 , up left , key-up leftalt")
    (dx, dy), _ = moved(rig, w)
    assert dx < -40 and dy > 20


@pytest.mark.config(WIDGETS)
def test_an_alt_right_drag_and_a_border_drag_resize_a_movable_widget(rig):
    w = widget(rig)

    rig.inp(f"goto-window {w['id']} 0.8 0.8 , key-down leftalt , down right , "
            "move 60 40 --steps 10 --ms 200 , sleep 0.1 , up right , key-up leftalt")
    grown = rig.settle(lambda: rig.window(w["id"]))
    assert grown["size"][0] > w["size"][0] + 30 and grown["size"][1] > w["size"][1] + 20

    left, top, right, bottom = screen_rect(rig, grown)
    rig.inp(f"goto {right + 3} {(top + bottom) // 2} , down left , "
            "move 60 0 --steps 10 --ms 200 , sleep 0.1 , up left")
    wider = rig.settle(lambda: rig.window(w["id"]))
    assert wider["size"][0] > grown["size"][0] + 30


@pytest.mark.config(WIDGETS)
def test_the_nudge_key_and_a_three_finger_swipe_move_a_movable_widget(rig):
    w = widget(rig)
    rig.inp(f"goto-window {w['id']} , click left")

    rig.inp("key-down leftmeta , key-down leftshift , key l , key-up leftshift , key-up leftmeta")
    (dx, dy), w = moved(rig, w)
    assert (dx, dy) == (20, 0)

    rig.inp(f"goto-window {w['id']} , pad-swipe 3 20 0")
    (dx, dy), _ = moved(rig, w)
    assert dx > 40 and abs(dy) < 5


@pytest.mark.config(WIDGETS)
def test_a_fixed_widget_takes_no_hand_route_but_msg_move(rig):
    w = widget(rig, "rig-fixed")
    x, y = title_bar(rig, w)

    rig.inp(f"goto {x} {y} , down left , move 80 40 --steps 10 --ms 200 , sleep 0.1 , up left , "
            f"goto-window {w['id']} , key-down leftalt , down left , "
            "move 80 40 --steps 10 --ms 200 , sleep 0.1 , up left , key-up leftalt")
    (dx, dy), w = moved(rig, w)
    assert (dx, dy) == (0, 0)

    rig.msg("move", "--id", w["id"], "--", w["position"][0] + 100, w["position"][1])
    (dx, dy), _ = moved(rig, w)
    assert (dx, dy) == (100, 0)
    assert rig.run("msg", "resize", "--id", str(w["id"]), "500", "300",
                   check=False).returncode != 0


@pytest.mark.config(WIDGETS)
def test_a_finger_drags_a_movable_widget_by_its_title_bar_and_not_a_fixed_one(rig):
    movable, fixed = widget(rig), widget(rig, "rig-fixed")
    # Apart, so neither drag can end in a snap.
    rig.msg("move", "--id", movable["id"], "--", 450, 0)
    rig.msg("move", "--id", fixed["id"], "--", -450, 0)
    rig.msg("camera", "--", 0, 0)
    rig.settle(rig.camera)
    movable = rig.settle(lambda: rig.window(movable["id"]))
    fixed = rig.settle(lambda: rig.window(fixed["id"]))

    # The drag on the fixed widget may pan the view, so it goes last.
    for w in (movable, fixed):
        x, y = title_bar(rig, w)
        rig.inp(f"touch-drag {x} {y} {x + 80} {y + 40}")

    (dx, dy), _ = moved(rig, movable)
    assert (dx, dy) == pytest.approx((80, -40), abs=2)
    (dx, dy), _ = moved(rig, fixed)
    assert (dx, dy) == (0, 0)


def drop_beside(rig, w, other, short):
    """Drag `w` by its title bar until its left edge is `short` px short of
    GAP from `other`'s right edge, at zoom 1."""
    target_left = other["position"][0] + other["size"][0] / 2 + GAP + short
    dx = round(target_left - (w["position"][0] - w["size"][0] / 2))
    dy = round(w["position"][1] - other["position"][1])
    x, y = title_bar(rig, w)
    rig.inp(f"goto {x} {y} , down left , move {dx} {dy} --steps 20 --ms 400 , sleep 0.2 , up left")
    return rig.settle(lambda: rig.window(w["id"]))


@pytest.mark.config(WIDGETS)
def test_a_movable_widget_snaps_to_another_widget_and_never_to_a_window(rig):
    window = rig.client("rig-window")
    rig.msg("move", "--id", window["id"], "--", 0, 0)
    window = rig.settle(lambda: rig.window(window["id"]))
    other = widget(rig, "rig-widget-other")
    rig.msg("move", "--id", other["id"], "--", 0, -1200)
    other = rig.settle(lambda: rig.window(other["id"]))
    w = widget(rig)
    rig.msg("move", "--id", w["id"], "--", 1500, 0)
    rig.msg("camera", "--", 700, 0)
    w = rig.settle(lambda: rig.window(w["id"]))

    near_window = drop_beside(rig, w, window, 8)
    left = near_window["position"][0] - near_window["size"][0] / 2
    assert left - (window["position"][0] + window["size"][0] / 2) == pytest.approx(GAP + 8, abs=1)

    rig.msg("move", "--id", w["id"], "--", 1500, -1200)
    rig.msg("camera", "--", 700, -1200)
    w = rig.settle(lambda: rig.window(w["id"]))
    near_widget = drop_beside(rig, w, other, 8)
    left = near_widget["position"][0] - near_widget["size"][0] / 2
    assert left - (other["position"][0] + other["size"][0] / 2) == pytest.approx(GAP, abs=1)

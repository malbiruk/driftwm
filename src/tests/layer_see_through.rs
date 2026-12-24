//! A bar with `click_through = "transparent"`: near what it draws it takes the
//! input as any bar, and everywhere else that goes to what is behind it.
//!
//! "bar" is 400x100 in the corner of the screen, over the window "behind", with
//! the view on the canvas origin, so canvas and screen points agree. It draws a
//! button and, 11 px apart, two strokes of a letter.

use std::fs::File;
use std::os::fd::AsFd;

use driftwm::config::BTN_LEFT;
use smithay::desktop::layer_map_for_output;
use smithay::utils::{Logical, Point};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_output::Transform;
use wayland_client::protocol::wl_shm::Format;
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor as MenuAnchor, Gravity};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use super::capture_rule::{Scene as Pixels, is_green};
use super::client::{
    ClientId, DataDeviceEvent, LayerConfigureProps, LayerSurface, PopupProps, TabletToolEvent,
    TouchEvent,
};
use super::input_backend::{
    FakeDevice, pen_proximity_in, pen_tip_down, pen_to, pointer_to, press, release, tablet_added,
    touch_down, touch_up, trackpad_scroll, wheel_notch_down,
};
use super::syncobj::Syncobj;
use super::{
    Fixture, TICK, canvas_loc, config, gl, map_layer_popup_with, map_window, park_view,
    pointer_focus, warnings_during, window_by_app_id,
};
use crate::state::StageWindow;
use crate::surface_tree::root_of;

type Rect = (i32, i32, i32, i32);

const RULE: &str = "[[layer_rules]]\nnamespace = \"bar\"\nclick_through = \"transparent\"\n";
const NO_TOUCH_BINDINGS: &str = "[bindings]\ndisable_defaults = [\"touch\"]\n";

const SIZE: (i32, i32) = (400, 100);
const BUTTON: Rect = (100, 60, 40, 20);
const DRAWN: [Rect; 3] = [BUTTON, (200, 60, 1, 20), (212, 60, 1, 20)];
const ON_BUTTON: (f64, f64) = (120.5, 70.5);
const IN_LETTER: (f64, f64) = (206.5, 70.5);
const GAP: (f64, f64) = (300.5, 30.5);
const OPAQUE: [u32; 4] = [u32::MAX; 4];

fn pt(at: (f64, f64)) -> Point<f64, Logical> {
    Point::from(at)
}

/// A picture in shared memory.
struct Shm {
    texels: (i32, i32),
    stride: i32,
    offset: i32,
    format: Format,
    bytes: Vec<u8>,
}

impl Shm {
    /// Nothing but `drawn`, in opaque green.
    fn of(texels: (i32, i32), drawn: &[Rect]) -> Self {
        Self::laid_out(texels, drawn, texels.0 * 4, 0)
    }

    /// `offset` into the pool, with rows `stride` apart. What is no part of the
    /// picture is solid.
    fn laid_out(texels: (i32, i32), drawn: &[Rect], stride: i32, offset: i32) -> Self {
        let mut bytes = vec![255; (offset + stride * texels.1) as usize];
        for y in 0..texels.1 {
            for x in 0..texels.0 {
                let inside = |&(left, top, w, h): &Rect| {
                    (left..left + w).contains(&x) && (top..top + h).contains(&y)
                };
                let pixel = if drawn.iter().any(inside) {
                    [0, 255, 0, 255]
                } else {
                    [0; 4]
                };
                let at = (offset + y * stride + x * 4) as usize;
                bytes[at..at + 4].copy_from_slice(&pixel);
            }
        }
        Self {
            texels,
            stride,
            offset,
            format: Format::Argb8888,
            bytes,
        }
    }

    fn attach(&self, bar: &LayerSurface) -> Memory {
        self.attach_to(bar, &bar.surface)
    }

    /// Attaches to `surface`, the bar's own or a child of it.
    fn attach_to(&self, bar: &LayerSurface, surface: &WlSurface) -> Memory {
        let file = super::client::shm_file(&self.bytes);
        let (w, h) = self.texels;
        let len = self.bytes.len() as i32;
        let pool = bar.shm.create_pool(file.as_fd(), len, &bar.qh, ());
        let buffer = pool.create_buffer(self.offset, w, h, self.stride, self.format, &bar.qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        Memory { file, pool, buffer }
    }
}

/// What the client holds of a picture it has attached.
struct Memory {
    file: File,
    pool: WlShmPool,
    buffer: WlBuffer,
}

/// Opens a surface in the top left corner of the screen, drawn by `draw`.
fn open(
    f: &mut Fixture,
    id: ClientId,
    namespace: &str,
    layer: Layer,
    draw: impl FnOnce(&LayerSurface),
) -> WlSurface {
    let bar = f.client(id).create_layer(None, layer, namespace);
    let surface = bar.surface.clone();
    bar.set_configure_props(LayerConfigureProps {
        size: Some((SIZE.0 as u32, SIZE.1 as u32)),
        anchor: Some(Anchor::Top | Anchor::Left),
        exclusive_zone: Some(0),
        ..Default::default()
    });
    bar.commit();
    f.roundtrip(id);
    let bar = f.client(id).layer(&surface);
    bar.set_size(SIZE.0 as u16, SIZE.1 as u16);
    draw(bar);
    bar.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

struct Scene {
    f: Fixture,
    behind: ClientId,
    bar_app: ClientId,
    bar: WlSurface,
}

/// The bar as `draw` leaves it, over "behind".
fn scene_with(toml: &str, draw: impl FnOnce(&LayerSurface)) -> Scene {
    let mut f = Fixture::with_config(config(toml));
    f.add_output(1, (1920, 1080));
    let behind = f.add_client();
    map_window(&mut f, behind, "behind", (900, 700));
    let window = window_by_app_id(&mut f, "behind").unwrap();
    let at = canvas_loc((0, 0).into());
    f.state().map_window(StageWindow::Client(window), at, false);
    let bar_app = f.add_client();
    let bar = open(&mut f, bar_app, "bar", Layer::Top, draw);
    park_view(&mut f, pt((0.0, 0.0)), 1.0);
    Scene {
        f,
        behind,
        bar_app,
        bar,
    }
}

fn scene(toml: &str) -> Scene {
    scene_with(toml, |bar| drop(Shm::of(SIZE, &DRAWN).attach(bar)))
}

impl Scene {
    fn sync(&mut self) {
        self.f.double_roundtrip(self.behind);
        self.f.double_roundtrip(self.bar_app);
    }

    /// The name of what has the pointer: a window, a layer surface or a menu.
    fn pointer_is_on(&mut self) -> String {
        let Some(focus) = pointer_focus(&mut self.f) else {
            return "nothing".to_owned();
        };
        let root = root_of(&focus);
        if let Some(layer) = self.f.state().find_layer(&root) {
            return layer.namespace().to_owned();
        }
        let window = self.f.state().window_for_surface(&root);
        window.map_or("menu", |_| "behind").to_owned()
    }

    fn lands_on(&mut self, at: (f64, f64)) -> String {
        pointer_to(&mut self.f, &FakeDevice::mouse(), pt(at));
        self.pointer_is_on()
    }

    /// Button events since the last call, for (behind, the bar).
    fn buttons(&mut self) -> (usize, usize) {
        self.sync();
        let [behind, bar] = [self.behind, self.bar_app]
            .map(|id| std::mem::take(&mut self.f.client(id).state.pointer_buttons).len());
        (behind, bar)
    }

    fn repaint(&mut self, drawn: &[Rect]) {
        let bar = self.f.client(self.bar_app).layer(&self.bar);
        Shm::of(SIZE, drawn).attach(bar);
        bar.commit();
        self.sync();
    }

    /// Whether the server has thrown the bar's app out. It clears a lost client
    /// away with the next request of any.
    fn bar_is_cut_off(&mut self) -> bool {
        self.f.client(self.behind).send_sync();
        self.f.pump(2);
        let output = self.f.state().active_output().unwrap();
        layer_map_for_output(&output).len() == 0
    }

    fn reload(&mut self, toml: &str) {
        self.f.state().reload_config_from_contents(toml);
        self.f.state().pending_mode_changes.clear();
        self.sync();
    }
}

#[test]
fn a_click_beside_what_the_bar_draws_reaches_the_window_only_with_the_rule() {
    let undone = format!("{RULE}\n[[layer_rules]]\nnamespace = \"*\"\nclick_through = false\n");
    for (toml, in_the_gap) in [(RULE, (2, 0)), ("", (0, 2)), (&undone, (0, 2))] {
        let mut s = scene(toml);
        let mouse = FakeDevice::mouse();
        for (at, expected) in [(GAP, in_the_gap), (ON_BUTTON, (0, 2))] {
            pointer_to(&mut s.f, &mouse, pt(at));
            press(&mut s.f, &mouse, BTN_LEFT);
            release(&mut s.f, &mouse, BTN_LEFT);
            assert_eq!(s.buttons(), expected, "at {at:?} with {toml:?}");
        }
    }
}

#[test]
fn what_is_drawn_reaches_8_px_beyond_itself() {
    let mut s = scene(RULE);
    let (left, top, w, h) = BUTTON;
    let [left, top] = [left, top].map(f64::from);
    let [right, bottom] = [left + f64::from(w), top + f64::from(h)];
    let (x, y) = ON_BUTTON;
    for (beside, further) in [
        ((left - 7.0, y), (left - 9.0, y)),
        ((right + 7.0, y), (right + 9.0, y)),
        ((x, top - 7.0), (x, top - 9.0)),
        ((x, bottom + 7.0), (x, bottom + 9.0)),
    ] {
        assert_eq!(s.lands_on(beside), "bar", "{beside:?}");
        assert_eq!(s.lands_on(further), "behind", "{further:?}");
    }
    assert_eq!(s.lands_on(IN_LETTER), "bar", "between two strokes");
}

/// Each picture shows the button where [`BUTTON`] is.
#[test]
fn it_is_found_in_a_picture_of_any_scale_crop_and_layout() {
    type Draw = fn(&LayerSurface);
    let pictures: [(&str, Draw); 5] = [
        ("twice as dense", |bar| {
            Shm::of((800, 200), &[(200, 120, 80, 40)]).attach(bar);
            bar.viewport.set_destination(-1, -1);
            bar.surface.set_buffer_scale(2);
        }),
        ("a part of the picture, enlarged", |bar| {
            Shm::of((500, 150), &[(100, 55, 20, 10)]).attach(bar);
            bar.viewport.set_source(50.0, 25.0, 200.0, 50.0);
        }),
        ("turned by a quarter", |bar| {
            Shm::of((100, 400), &[(60, 260, 20, 40)]).attach(bar);
            bar.surface.set_buffer_transform(Transform::_90);
        }),
        ("rows further apart than they are long", |bar| {
            Shm::laid_out(SIZE, &[BUTTON], 4 * 500, 0).attach(bar);
        }),
        ("further back in the memory", |bar| {
            Shm::laid_out(SIZE, &[BUTTON], 4 * 400, 4 * 400 * 50).attach(bar);
        }),
    ];
    for (what, draw) in pictures {
        let mut s = scene_with(RULE, draw);
        for (at, expected) in [
            (ON_BUTTON, "bar"),
            ((95.0, 55.0), "bar"),
            ((145.0, 85.0), "bar"),
            ((88.0, 70.0), "behind"),
            ((152.0, 70.0), "behind"),
            ((120.0, 48.0), "behind"),
            ((120.0, 92.0), "behind"),
            ((390.0, 95.0), "behind"),
        ] {
            assert_eq!(s.lands_on(at), expected, "{what}, at {at:?}");
        }
    }
}

/// Every way a client can turn its picture, with a part of it shown: the bar
/// takes the pointer exactly where the screen shows something of it nearby.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn it_takes_the_pointer_where_the_screen_shows_it_however_its_picture_is_turned() {
    let _gl = gl::lock();
    for turn in [
        Transform::Normal,
        Transform::_90,
        Transform::_180,
        Transform::_270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ] {
        let Some(mut s) = Pixels::sized("layer see-through", RULE, 1.0, SIZE, (1.0, 100)) else {
            return;
        };
        let on_its_side = [
            Transform::_90,
            Transform::_270,
            Transform::Flipped90,
            Transform::Flipped270,
        ]
        .contains(&turn);
        let texels = if on_its_side { (200, 800) } else { (800, 200) };
        let drawn = [(130, 60, 40, 30), (140, 140, 10, 30)];
        open(&mut s.f, s.client, "bar", Layer::Top, |bar| {
            Shm::of(texels, &drawn).attach(bar);
            bar.surface.set_buffer_transform(turn);
            bar.surface.set_buffer_scale(2);
            bar.viewport.set_source(20.0, 5.0, 320.0, 80.0);
        });

        let screen = s.pictures(&[]).0;
        let shows = |(x, y): (i32, i32), reach: i32| {
            (y - reach..y + reach).any(|row| {
                (x - reach..x + reach).any(|column| {
                    let seen = (0..SIZE.0).contains(&column) && (0..SIZE.1).contains(&row);
                    seen && is_green(screen.px[(row * SIZE.0 + column) as usize])
                })
            })
        };
        let mut found = [0, 0];
        for y in (3..SIZE.1).step_by(5) {
            for x in (3..SIZE.0).step_by(5) {
                // At the rim, half a pixel decides.
                if shows((x, y), 7) != shows((x, y), 9) {
                    continue;
                }
                let at = pt((f64::from(x), f64::from(y)));
                pointer_to(&mut s.f, &FakeDevice::mouse(), at);
                let on_bar = pointer_focus(&mut s.f).is_some();
                assert_eq!(on_bar, shows((x, y), 8), "{turn:?}, at {x}, {y}");
                found[usize::from(on_bar)] += 1;
            }
        }
        assert!(found.into_iter().all(|n| n > 20), "{turn:?}: {found:?}");
    }
}

/// A see-through child in a see-through bar, with a drawn one in it at
/// (290, 40).
#[test]
fn a_child_surface_drawn_over_the_see_through_bar_takes_the_pointer() {
    let mut s = scene_with(RULE, |bar| drop(Shm::of(SIZE, &[]).attach(bar)));
    let (id, bar) = (s.bar_app, s.bar.clone());
    let child = s.f.client(id).create_subsurface(&bar, (250, 10), (100, 80));
    s.f.client(id).state.paint = OPAQUE;
    s.f.client(id).create_subsurface(&child, (40, 30), (20, 20));
    child.commit();
    bar.commit();
    s.sync();

    for at in [(300.0, 50.0), (283.0, 50.0), (300.0, 67.0)] {
        assert_eq!(s.lands_on(at), "bar", "{at:?}");
    }
    for at in [(281.0, 50.0), (300.0, 69.0), (50.0, 40.0)] {
        assert_eq!(s.lands_on(at), "behind", "{at:?}");
    }
}

/// The child is drawn below the bar's own surface, and asked after it.
#[test]
fn a_see_through_child_below_the_bar_changes_nothing_about_the_bar() {
    for (format, lines) in [(Format::Argb8888, 0), (Format::Xrgb8888, 1)] {
        let said = warnings_during(|| {
            let mut s = scene_with(RULE, |bar| {
                let mut picture = Shm::of(SIZE, &DRAWN);
                picture.format = format;
                picture.attach(bar);
            });
            let (id, bar) = (s.bar_app, s.bar.clone());
            let size = (SIZE.0 as u16, SIZE.1 as u16);
            let client = s.f.client(id);
            let (_, place) = client.create_subsurface_with_role(&bar, (0, 0), size);
            place.place_below(&bar);
            bar.commit();
            s.sync();
            assert_eq!(s.lands_on(ON_BUTTON), "bar", "{format:?}");
        });
        let found = said.matches("click_through has no effect").count();
        assert_eq!(found, lines, "{format:?}: {said}");
    }
}

/// Every child is 5 times as dense as the canvas, so one takes 6400 pixels.
#[test]
fn a_bar_with_too_many_pixels_around_the_point_is_solid() {
    for (children, expected) in [(1, "behind"), (2, "bar")] {
        let mut s = scene_with(RULE, |bar| drop(Shm::of(SIZE, &[]).attach(bar)));
        let (id, bar) = (s.bar_app, s.bar.clone());
        for _ in 0..children {
            let client = s.f.client(id);
            let child = client.create_subsurface(&bar, (200, 0), (200, 100));
            Shm::of((1000, 500), &[]).attach_to(client.layer(&bar), &child);
            child.commit();
        }
        bar.commit();
        s.sync();
        assert_eq!(s.lands_on((300.0, 50.0)), expected, "{children}");
    }
}

/// A read would fault and cut the app off, as the memory is empty.
#[test]
fn nothing_is_read_of_a_large_picture_shown_in_one_pixel() {
    let mut memory = None;
    let mut s = scene_with(RULE, |bar| {
        memory = Some(Shm::of((2000, 1000), &[]).attach(bar));
        bar.viewport.set_destination(1, 1);
    });
    memory.unwrap().file.set_len(0).unwrap();
    assert_eq!(s.lands_on((0.5, 0.5)), "bar");
    assert!(!s.bar_is_cut_off());
}

#[test]
fn a_menu_of_the_bar_keeps_all_of_itself() {
    let mut s = scene(RULE);
    let (id, bar) = (s.bar_app, s.bar.clone());
    let props = PopupProps {
        anchor_rect: (290, 40, 1, 1),
        anchor: MenuAnchor::BottomRight,
        gravity: Gravity::BottomRight,
        ..Default::default()
    };
    let menu = map_layer_popup_with(&mut s.f, id, &bar, props);
    super::popups::grow_popup(&mut s.f, id, &menu, (200, 100));

    // The menu is see-through too, and lies over the gap and below the bar.
    assert_eq!(s.lands_on((350.0, 60.0)), "menu");
    assert_eq!(s.lands_on((350.0, 120.0)), "menu");
    assert_eq!(s.lands_on(GAP), "behind");
}

/// The alpha of the first two is 0 in every texel, and they are drawn opaque.
#[test]
fn a_bar_without_alpha_is_solid_and_one_line_says_so() {
    for (format, solid) in [
        (Format::Xrgb8888, true),
        (Format::Xbgr8888, true),
        (Format::Argb8888, false),
        (Format::Abgr8888, false),
    ] {
        let said = warnings_during(|| {
            let mut s = scene_with(RULE, |bar| {
                let mut picture = Shm::of(SIZE, &[]);
                picture.format = format;
                picture.attach(bar);
            });
            for at in [ON_BUTTON, GAP, IN_LETTER] {
                let expected = if solid { "bar" } else { "behind" };
                assert_eq!(s.lands_on(at), expected, "{format:?}");
                s.sync();
            }
        });
        let lines = said.matches("click_through has no effect").count();
        assert_eq!(lines, usize::from(solid), "{format:?}: {said}");
    }
}

#[test]
#[ignore = "needs a DRM render node that can wait on a syncobj, and Mesa surfaceless EGL"]
fn a_bar_drawn_by_the_graphics_card_is_solid_and_one_line_says_so() {
    const TEST: &str = "a_bar_drawn_by_the_graphics_card_is_solid_and_one_line_says_so";
    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer(TEST) else {
        return;
    };
    let mut f = Fixture::with_config(config(RULE));
    f.add_output(1, (1920, 1080));
    gl::install(&mut f, renderer);
    let Some(sync) = Syncobj::enable(&mut f, TEST) else {
        return;
    };
    if !sync.offer_dmabufs(&mut f, TEST) {
        return;
    }
    let id = f.add_client();
    f.double_roundtrip(id);
    let buffer = sync.dmabuf(f.client(id));
    let said = warnings_during(|| {
        open(&mut f, id, "bar", Layer::Top, |bar| {
            bar.surface.attach(Some(&buffer.proxy), 0, 0);
        });
        for at in [ON_BUTTON, GAP] {
            super::input_backend::pointer_to_screen(&mut f, &FakeDevice::mouse(), pt(at));
            assert!(pointer_focus(&mut f).is_some(), "at {at:?}");
            f.double_roundtrip(id);
        }
    });
    assert_eq!(
        said.matches("click_through has no effect").count(),
        1,
        "{said}"
    );
    gl::uninstall(&mut f);
}

/// A bar that animates would else take the pointer and give it back, over and
/// over.
#[test]
fn under_a_resting_pointer_a_repaint_changes_nothing_until_it_moves() {
    const EVERYWHERE: [Rect; 1] = [(0, 0, 400, 100)];
    let mut s = scene(RULE);
    assert_eq!(s.lands_on(GAP), "behind");
    s.repaint(&EVERYWHERE);
    assert_eq!(s.pointer_is_on(), "behind", "at rest");
    let (x, y) = GAP;
    assert_eq!(s.lands_on((x + 1.0, y)), "bar", "moved");

    s.repaint(&[]);
    assert_eq!(s.pointer_is_on(), "bar", "at rest");
    assert_eq!(s.lands_on(GAP), "behind", "moved");
}

/// The place of the pointer on the screen is worked out from the canvas, a bit
/// differently at every step of the view.
#[test]
fn a_view_that_moves_under_a_resting_pointer_is_no_motion() {
    let mut s = scene(RULE);
    assert_eq!(s.lands_on(GAP), "behind");
    s.repaint(&[(0, 0, 400, 100)]);
    for step in 1..50 {
        let camera = f64::from(step) * 0.3;
        let zoom = 1.0 - f64::from(step) * 0.003;
        let state = s.f.state();
        state.set_camera(pt((camera, camera)));
        state.set_zoom(zoom);
        state.warp_pointer(pt((camera + GAP.0 / zoom, camera + GAP.1 / zoom)));
        s.f.state().refresh_pointer_focus();
        assert_eq!(s.pointer_is_on(), "behind", "step {step}");
    }
}

#[test]
fn a_reload_counts_at_once_for_a_resting_pointer() {
    let mut s = scene("");
    assert_eq!(s.lands_on(GAP), "bar");
    s.reload(RULE);
    assert_eq!(s.pointer_is_on(), "behind");
    s.reload("");
    assert_eq!(s.pointer_is_on(), "bar");
}

/// A bar on the canvas lies below the windows and above the widgets.
#[test]
fn of_two_bars_on_the_canvas_only_the_one_with_the_rule_lets_the_pointer_through() {
    let place = |y: i32, more: &str| {
        format!("[[layer_rules]]\nnamespace = \"bar\"\nposition = [200, {y}]\n{more}\n")
    };
    let widget = "[[window_rules]]\napp_id = \"behind\"\nwidget = true\n";
    let click_through = "click_through = \"transparent\"";
    let rules = [place(-50, ""), place(-250, click_through)].concat();
    let mut s = scene(&(widget.to_owned() + &rules));
    let id = s.bar_app;
    open(&mut s.f, id, "bar", Layer::Top, |bar| {
        Shm::of(SIZE, &DRAWN).attach(bar);
    });
    park_view(&mut s.f, pt((0.0, 0.0)), 1.0);

    let lower = |(x, y): (f64, f64)| (x, y + 200.0);
    assert_eq!(s.lands_on(GAP), "bar", "the first has no rule");
    assert_eq!(s.lands_on(lower(ON_BUTTON)), "bar");
    assert_eq!(s.lands_on(lower(GAP)), "behind");
}

#[test]
fn through_the_upper_of_two_bars_the_lower_one_answers_by_its_own_rule() {
    for (rule, expected) in [("", "lower"), (RULE, "behind")] {
        let lower = rule.replace("bar", "lower");
        let mut s = scene(&(RULE.replace("bar", "upper") + &lower));
        let id = s.bar_app;
        let button = [(300, 60, 40, 20)];
        for (name, drawn) in [("lower", &button[..]), ("upper", &DRAWN)] {
            open(&mut s.f, id, name, Layer::Overlay, |bar| {
                Shm::of(SIZE, drawn).attach(bar);
            });
        }
        s.f.client(id).layer(&s.bar.clone()).layer_surface.destroy();
        s.sync();

        assert_eq!(s.lands_on(ON_BUTTON), "upper");
        assert_eq!(s.lands_on((320.0, 70.0)), "lower");
        assert_eq!(s.lands_on(GAP), expected, "the lower with {rule:?}");
    }
}

/// Such a panel lies below all windows, so what is behind it is the canvas.
#[test]
fn a_scroll_in_the_gap_of_a_panel_below_the_windows_pans() {
    for layer in [Layer::Bottom, Layer::Background] {
        let mut f = Fixture::with_config(config(RULE));
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        open(&mut f, id, "bar", layer, |bar| {
            Shm::of(SIZE, &DRAWN).attach(bar);
        });
        park_view(&mut f, pt((0.0, 0.0)), 1.0);
        pointer_to(&mut f, &FakeDevice::mouse(), pt(ON_BUTTON));
        assert!(pointer_focus(&mut f).is_some(), "{layer:?}");
        pointer_to(&mut f, &FakeDevice::mouse(), pt(GAP));
        assert!(pointer_focus(&mut f).is_none(), "{layer:?}");
        trackpad_scroll(&mut f, &FakeDevice::touchpad());
        assert_ne!(f.state().camera(), pt((0.0, 0.0)), "{layer:?}");
    }
}

#[test]
fn a_scroll_a_finger_and_a_pen_in_the_gap_reach_the_window() {
    let mut s = scene(&format!("{NO_TOUCH_BINDINGS}{RULE}"));
    let pen = FakeDevice::tablet();
    for id in [s.behind, s.bar_app] {
        s.f.client(id).get_tablet_seat();
    }
    s.sync();
    tablet_added(&mut s.f, &pen);

    for (at, expected) in [(GAP, [true, false]), (ON_BUTTON, [false, true])] {
        pointer_to(&mut s.f, &FakeDevice::mouse(), pt(at));
        wheel_notch_down(&mut s.f, &FakeDevice::mouse());
        touch_down(&mut s.f, pt(at), 0);
        touch_up(&mut s.f, 0);
        pen_proximity_in(&mut s.f, &pen, pt(at));
        pen_to(&mut s.f, &pen, pt(at));
        pen_tip_down(&mut s.f, &pen);
        super::input_backend::pen_tip_up(&mut s.f, &pen);
        super::input_backend::pen_proximity_out(&mut s.f, &pen);
        s.sync();

        let got = [s.behind, s.bar_app].map(|id| {
            let state = &mut s.f.client(id).state;
            [
                !std::mem::take(&mut state.pointer_axes).is_empty(),
                std::mem::take(&mut state.touch_events).contains(&TouchEvent::Down),
                std::mem::take(&mut state.tablet_tool_events).contains(&TabletToolEvent::Down),
            ]
        });
        assert_eq!(got, expected.map(|gets| [gets; 3]), "at {at:?}");
    }
}

#[test]
fn a_drop_in_the_gap_reaches_the_window() {
    let mut s = scene(RULE);
    for id in [s.behind, s.bar_app] {
        s.f.client(id).get_data_device();
    }
    let mouse = FakeDevice::mouse();
    pointer_to(&mut s.f, &mouse, pt((500.0, 400.0)));
    press(&mut s.f, &mouse, BTN_LEFT);
    s.sync();
    let id = s.behind;
    let origin = s.f.client(id).state.windows[0].surface.clone();
    let serial = s.f.client(id).state.pointer_button_serial.unwrap();
    s.f.client(id).start_drag(&origin, serial);
    s.f.roundtrip(id);
    pointer_to(&mut s.f, &mouse, pt(GAP));
    s.sync();
    release(&mut s.f, &mouse, BTN_LEFT);
    s.sync();

    let events = |s: &mut Scene, id| s.f.client(id).state.data_device_events.clone();
    assert!(events(&mut s, id).contains(&DataDeviceEvent::Drop));
    let bar = s.bar_app;
    assert_eq!(events(&mut s, bar), []);
}

#[test]
fn a_held_button_stays_with_what_it_was_pressed_on() {
    let mut s = scene(RULE);
    let mouse = FakeDevice::mouse();
    for (from, to, expected) in [(ON_BUTTON, GAP, (0, 2)), (GAP, ON_BUTTON, (2, 0))] {
        pointer_to(&mut s.f, &mouse, pt(from));
        press(&mut s.f, &mouse, BTN_LEFT);
        s.sync();
        pointer_to(&mut s.f, &mouse, pt(to));
        s.sync();
        release(&mut s.f, &mouse, BTN_LEFT);
        assert_eq!(s.buttons(), expected, "from {from:?} to {to:?}");
    }
}

/// Else the view would slide while the pointer goes for the window behind.
#[test]
fn at_the_edge_of_the_screen_the_gap_holds_the_view_like_the_bar() {
    let pan = "[navigation.edge_pan]\ncursor_pan = true\ncursor_zone = 200.0\n";
    let mut s = scene(&format!("{pan}{RULE}"));
    let mut pans_at = |at| {
        park_view(&mut s.f, pt((0.0, 0.0)), 1.0);
        pointer_to(&mut s.f, &FakeDevice::mouse(), pt(at));
        s.f.state().refresh_cursor_edge_pan();
        s.f.state().tick_viewports(TICK);
        s.f.state().camera() != pt((0.0, 0.0))
    };
    assert!(pans_at((5.0, 300.0)), "beside the bar");
    assert!(!pans_at((5.0, 30.0)), "in its gap");
}

#[test]
fn a_bar_that_gives_its_memory_back_after_drawing_is_read_all_the_same() {
    let mut memory = None;
    let mut s = scene_with(RULE, |bar| {
        memory = Some(Shm::of(SIZE, &DRAWN).attach(bar));
    });
    let Memory { file, pool, buffer } = memory.unwrap();
    buffer.destroy();
    pool.destroy();
    drop(file);
    s.sync();
    assert_eq!(s.lands_on(GAP), "behind");
    assert_eq!(s.lands_on(ON_BUTTON), "bar");
}

/// The file behind the bar's memory gets empty, so that a read of it faults. An
/// app that does this is cut off, but only where something reads.
#[test]
fn an_app_that_takes_its_memory_away_takes_only_itself_down() {
    for (toml, gives_back, read) in [("", false, false), (RULE, false, true), (RULE, true, true)] {
        let mut memory = None;
        let mut s = scene_with(toml, |bar| {
            memory = Some(Shm::of(SIZE, &DRAWN).attach(bar));
        });
        let Memory { file, pool, buffer } = memory.unwrap();
        if gives_back {
            buffer.destroy();
            pool.destroy();
            s.sync();
        }
        file.set_len(0).unwrap();
        assert_eq!(s.lands_on(GAP), "bar", "what can't be read is solid");

        assert_eq!(s.bar_is_cut_off(), read, "{toml:?}, {gives_back}");
        s.f.kill_client(s.bar_app);
    }
}

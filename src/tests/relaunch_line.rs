//! A stand-in that carries a relaunch command draws it as a second, smaller line
//! under its app name. The name and the line sit as one block where the name
//! alone would, a click on either relaunches, and changing the command over IPC
//! re-rasters the stand-in.
//!
//! Text only rasterizes once the font scan has found fonts; each scenario loads
//! them first and self-skips on a machine that has none.

use std::rc::Rc;

use driftwm::config::Config;
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::{Fixture, gl};
use crate::decorations::DecorationHit;
use crate::input::DecoTarget;
use crate::ipc::protocol::{Request, WindowSelector};
use crate::state::{RelaunchCommand, StageWindow, SuspendedId, SuspendedWindow};

type Rect = Rectangle<i32, Logical>;

const POS: (i32, i32) = (60, 80);
const BODY: (i32, i32) = (400, 300);
/// Horizontal padding the name and the line ellipsize inside.
const SIDE_PAD: i32 = 24;

/// Load the font scan synchronously. `false` when the machine has no fonts, in
/// which case the caller returns early: nothing can rasterize.
fn fonts_loaded() -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    driftwm::text::warm_fonts(move || {
        let _ = tx.send(());
    });
    rx.recv_timeout(std::time::Duration::from_secs(60))
        .expect("the font scan finishes");
    let config = Config::default().decorations;
    let drawn = driftwm::text::fit_text("x", &config.font, 13.0, config.font_weight, 1000).0;
    if drawn.is_empty() {
        eprintln!("skipping: no fonts installed");
    }
    !drawn.is_empty()
}

fn standin(f: &mut Fixture, body: (i32, i32)) -> (SuspendedId, Rc<SuspendedWindow>) {
    let sid = f.state().insert_suspended_for_test(
        1,
        Point::from(POS),
        Size::from(body),
        "kitty",
        "kitty",
    );
    (sid, f.state().find_suspended(sid).unwrap())
}

fn fixture() -> Fixture {
    let mut f = Fixture::with_config(Config::default());
    f.add_output(1, (1920, 1080));
    f
}

fn set_command(s: &SuspendedWindow, command: &[&str], label: Option<&str>) {
    let argv = command.iter().map(|w| w.to_string()).collect();
    *s.relaunch_command.borrow_mut() = RelaunchCommand::new(argv, label.map(String::from));
}

/// Build the stand-in's chrome as the render pass does, and read back the name
/// and relaunch-line rects.
fn laid_out(f: &mut Fixture, sid: SuspendedId) -> (Rect, Option<Rect>) {
    f.state().build_suspended_chrome_for_test(sid, false, true);
    let s = f.state().find_suspended(sid).unwrap();
    let chrome = s.chrome.borrow();
    (
        chrome.label_rect.expect("the name is drawn"),
        chrome.relaunch_line_rect,
    )
}

fn bar(f: &mut Fixture) -> i32 {
    f.state().config.decorations.title_bar_height
}

/// Where the name sits when nothing is under it.
fn name_alone_y(body_h: i32, bar: i32, name: Rect) -> i32 {
    (body_h - bar - name.size.h) / 2
}

fn command_request(
    sid: SuspendedId,
    f: &mut Fixture,
) -> impl Fn(Option<&[&str]>, Option<&str>, bool) -> Request + use<> {
    let element = StageWindow::Suspended(f.state().find_suspended(sid).unwrap());
    let ipc_id = f.state().stage.id_of(&element).unwrap().0;
    move |command, label, clear| Request::RelaunchCommand {
        window: Some(WindowSelector::Id(ipc_id)),
        pids: Vec::new(),
        command: command.map(|c| c.iter().map(|w| w.to_string()).collect()),
        label: label.map(String::from),
        clear,
    }
}

fn send(f: &mut Fixture, request: Request) {
    let reply = crate::ipc::dispatch(request, f.state());
    assert!(reply.is_ok(), "{reply:?}");
}

/// Without a relaunch command the stand-in draws only its name, centred where it
/// always sat.
#[test]
fn no_command_draws_no_line_and_the_name_sits_alone() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, _) = standin(&mut f, BODY);
    let bar = bar(&mut f);

    let (name, line) = laid_out(&mut f, sid);

    assert_eq!(line, None, "no line without a command");
    assert_eq!(name.loc.y, name_alone_y(BODY.1, bar, name));
    f.state().dismiss_suspended(sid);
}

/// A command without a label draws a line directly under the name, and the two
/// are centred together as one block.
#[test]
fn command_without_label_stacks_a_line_under_the_name_as_one_centred_block() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);
    let bar = bar(&mut f);
    let alone = laid_out(&mut f, sid).0;

    set_command(&s, &["kitty", "--class", "notes"], None);
    let (name, line) = laid_out(&mut f, sid);
    let line = line.expect("the command draws a line");

    assert_eq!(
        line.loc.y,
        name.loc.y + name.size.h,
        "line sits under the name"
    );
    assert_eq!(
        name.loc.y,
        (BODY.1 - bar - name.size.h - line.size.h) / 2,
        "the block is centred where the name alone sat"
    );
    assert!(name.loc.y < alone.loc.y, "the name made room for the line");
    assert_eq!(line.loc.x, (BODY.0 - line.size.w) / 2, "line is centred");
    assert_eq!(name.loc.x, (BODY.0 - name.size.w) / 2, "name is centred");
    f.state().dismiss_suspended(sid);
}

/// The line shows the label when there is one, instead of the command words.
#[test]
fn line_prefers_the_label_over_the_command_words() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);

    set_command(&s, &["kitty", "x"], Some("notes"));
    let labelled = laid_out(&mut f, sid).1.unwrap().size;
    set_command(&s, &["notes"], None);
    let plain = laid_out(&mut f, sid).1.unwrap().size;

    assert_eq!(labelled, plain);
    f.state().dismiss_suspended(sid);
}

/// Without a label the line is the command's words joined by single spaces.
#[test]
fn line_joins_the_command_words_with_one_space() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);

    set_command(&s, &["kitty", "nvim"], None);
    let words = laid_out(&mut f, sid).1.unwrap().size;
    set_command(&s, &["kitty nvim"], None);
    let one_word = laid_out(&mut f, sid).1.unwrap().size;

    assert_eq!(words, one_word);
    f.state().dismiss_suspended(sid);
}

/// A command too long for the body is cut to fit rather than dropped or drawn
/// past the padding.
#[test]
fn a_long_command_is_cut_to_the_padded_body_width() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let narrow = (200, 300);
    let (sid, s) = standin(&mut f, narrow);

    set_command(
        &s,
        &[
            "a-very-long-program-name",
            "--with-many-arguments-and-flags",
        ],
        None,
    );
    let line = laid_out(&mut f, sid).1.expect("a cut line is still drawn");

    assert!(line.size.w <= narrow.0 - 2 * SIDE_PAD, "{line:?}");
    f.state().dismiss_suspended(sid);
}

/// A body exactly tall enough for both lines draws the line; one pixel shorter
/// leaves it out and the name back where it sits alone.
#[test]
fn line_is_left_out_when_the_body_is_one_pixel_too_short() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);
    let bar = bar(&mut f);
    set_command(&s, &["kitty", "nvim"], None);
    let (name, line) = laid_out(&mut f, sid);
    let (name_h, line_h) = (name.size.h, line.unwrap().size.h);

    s.size.set(Size::from((BODY.0, bar + name_h + line_h)));
    let (_, fits) = laid_out(&mut f, sid);
    s.size.set(Size::from((BODY.0, bar + name_h + line_h - 1)));
    let (squeezed_name, squeezed) = laid_out(&mut f, sid);

    assert!(fits.is_some(), "exactly tall enough keeps the line");
    assert_eq!(squeezed, None, "one pixel short drops the line");
    assert_eq!(
        squeezed_name.loc.y,
        name_alone_y(bar + name_h + line_h - 1, bar, squeezed_name),
        "the name stays where it sits alone"
    );
    f.state().dismiss_suspended(sid);
}

/// Clicking the name or the line under it relaunches; the rest of the body only
/// focuses.
#[test]
fn clicking_the_line_relaunches_and_the_rest_of_the_body_does_not() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);
    set_command(&s, &["kitty", "nvim"], None);
    let (name, line) = laid_out(&mut f, sid);
    let line = line.unwrap();

    let canvas = |p: Point<i32, Logical>| Point::from(((POS.0 + p.x) as f64, (POS.1 + p.y) as f64));
    let centre = |r: Rect| Point::from((r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2));
    let hit = |f: &mut Fixture, p| match f.state().decoration_under(canvas(p)) {
        Some((DecoTarget::Suspended(_), hit)) => Some(hit),
        _ => None,
    };

    assert!(
        matches!(hit(&mut f, centre(line)), Some(DecorationHit::Label)),
        "line"
    );
    assert!(
        matches!(hit(&mut f, centre(name)), Some(DecorationHit::Label)),
        "name"
    );
    assert!(
        matches!(hit(&mut f, Point::from((5, 5))), Some(DecorationHit::Body)),
        "corner"
    );
    f.state().dismiss_suspended(sid);
}

fn ipc_re_rasters_at_scale(scale: f64) {
    if !fonts_loaded() {
        return;
    }
    let mut f = Fixture::with_config(Config::default());
    f.add_output_scaled(1, (1920, 1080), scale);
    let (sid, _) = standin(&mut f, BODY);
    let request = command_request(sid, &mut f);
    let alone = laid_out(&mut f, sid).0;

    send(&mut f, request(Some(&["kitty"]), None, false));
    let first = laid_out(&mut f, sid)
        .1
        .expect("a command set over IPC shows");
    send(
        &mut f,
        request(Some(&["kitty"]), Some("a considerably longer label"), false),
    );
    let longer = laid_out(&mut f, sid)
        .1
        .expect("the label replaces the text");
    send(&mut f, request(None, None, true));
    let (name, cleared) = laid_out(&mut f, sid);

    assert!(longer.size.w > first.size.w, "{longer:?} vs {first:?}");
    assert_eq!(cleared, None, "clearing removes the line");
    assert_eq!(name, alone, "the name returns to where it sat alone");
    f.state().dismiss_suspended(sid);
}

/// A command set, changed and cleared over IPC re-rasters the stand-in even
/// though its size, scale and launching flag never change.
#[test]
fn ipc_command_changes_re_raster_the_line() {
    ipc_re_rasters_at_scale(1.0);
}

/// As above at output scale 2, where the buffers are twice the logical size.
#[test]
fn ipc_command_changes_re_raster_the_line_at_scale_2() {
    ipc_re_rasters_at_scale(2.0);
}

/// The bytes of a frame show the line, and clearing the command gives the
/// original frame back exactly.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn pixels_show_the_line_and_clearing_restores_the_frame() {
    use smithay::utils::{Physical, Scale};

    let _gl = gl::lock();
    let Some(renderer) = gl::surfaceless_renderer("relaunch line pixels") else {
        return;
    };
    if !fonts_loaded() {
        return;
    }
    let (w, h) = (800u16, 600u16);
    let mut f = Fixture::with_config(Config::default());
    let output = f.add_output_scaled(1, (w, h), 1.0);
    gl::install(&mut f, renderer);
    f.state().with_output_state(|os| {
        os.zoom = 1.0;
        os.camera = Point::from((0.0, 0.0));
    });
    let (sid, _) = standin(&mut f, BODY);
    let request = command_request(sid, &mut f);

    let frame = |f: &mut Fixture| {
        let mut backend = f.state().backend.take().unwrap();
        let bytes = {
            let renderer = backend.renderer();
            let elements = crate::render::compose_frame(f.state(), renderer, &output, Vec::new());
            let refs: Vec<&crate::render::OutputRenderElements> = elements.iter().collect();
            crate::render::render_elements_to_rgba(
                renderer,
                Size::<i32, Physical>::from((w as i32, h as i32)),
                Scale::from(1.0),
                &refs,
            )
            .unwrap()
        };
        f.state().backend = Some(backend);
        bytes
    };

    let before = frame(&mut f);
    send(&mut f, request(Some(&["kitty", "nvim"]), None, false));
    let with_line = frame(&mut f);
    send(&mut f, request(None, None, true));
    let after = frame(&mut f);

    let name = output.name();
    f.state().render.remove_output(&name);
    gl::uninstall(&mut f);
    // Dismissed once headless again: with a renderer it would leave a fade the
    // fixture never ticks away.
    f.state().dismiss_suspended(sid);

    assert_ne!(before, with_line, "the command shows in the frame");
    assert!(before == after, "clearing the command restores the frame");
}

/// A line break inside a label draws as a space, not as a second line laid
/// over the first.
#[test]
fn a_line_break_in_the_label_draws_as_a_space() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);

    set_command(&s, &["kitty"], Some("notes\nmore"));
    let broken = laid_out(&mut f, sid).1.unwrap().size;
    set_command(&s, &["kitty"], Some("notes more"));
    let spaced = laid_out(&mut f, sid).1.unwrap().size;

    assert_eq!(broken, spaced);
    f.state().dismiss_suspended(sid);
}

/// The socket accepts a command of up to a mebibyte, and the line is shaped on
/// the render thread: it is cut to what can show before any of it is shaped.
#[test]
fn a_huge_command_draws_a_cut_line_without_stalling() {
    if !fonts_loaded() {
        return;
    }
    let mut f = fixture();
    let (sid, s) = standin(&mut f, BODY);
    let script = "x".repeat(1 << 20);
    set_command(&s, &["sh", "-c", &script], None);

    let start = std::time::Instant::now();
    let line = laid_out(&mut f, sid).1.expect("a cut line is drawn");

    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    assert!(line.size.w <= BODY.0 - 2 * SIDE_PAD, "{line:?}");
    f.state().dismiss_suspended(sid);
}

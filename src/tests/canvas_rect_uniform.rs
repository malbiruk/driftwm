//! `u_canvas_rect`, the `[canvas]` rect a background shader may read: what it
//! draws on each kind of canvas, on every path that draws the background, and
//! under a still view when the windows' box moves.
//!
//! `#[ignore]`d like the other GL scenarios; each takes [`gl::lock`] first.

use std::path::{Path, PathBuf};
use std::time::Instant;

use image::{Rgba, RgbaImage};
use smithay::backend::renderer::element::Element;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::output::Output;
use smithay::utils::{Physical, Point, Scale, Size};

use driftwm::canvas::CanvasRect;

use crate::ipc::protocol::{Request, WindowSelector};
use crate::render::OutputRenderElements;
use crate::state::output_state;

use super::blur_pixels::{install_with_blur, uninstall_with_blur};
use super::real::TempDir;
use super::render_pixels::solid_bgra;
use super::view_velocity::baked;
use super::{Fixture, config, gl, map_window_shm, park_view, tick_until_settled, window_by_app_id};

const OUTPUT: (u16, u16) = (320, 200);

/// The rect in four bands across the output, left to right: left, top, width
/// and height, each a 16-bit two's complement number, its low byte in red and
/// its high byte in green.
const RECT_BANDS: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec4 u_canvas_rect;
void main() {
    float band = floor(v_coords.x * 4.0);
    float v = band < 0.5 ? u_canvas_rect.x
        : band < 1.5 ? u_canvas_rect.y
        : band < 2.5 ? u_canvas_rect.z
        : u_canvas_rect.w;
    float n = mod(v, 65536.0);
    gl_FragColor = vec4(mod(n, 256.0) / 255.0, floor(n / 256.0) / 255.0, 0.0, 1.0);
}
"#;

/// [`RECT_BANDS`] as a texture shader, the image's blue in blue.
const TEXTURED_RECT_BANDS: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform vec4 u_canvas_rect;
void main() {
    float band = floor(v_coords.x * 4.0);
    float v = band < 0.5 ? u_canvas_rect.x
        : band < 1.5 ? u_canvas_rect.y
        : band < 2.5 ? u_canvas_rect.z
        : u_canvas_rect.w;
    float n = mod(v, 65536.0);
    vec3 rect = vec3(mod(n, 256.0) / 255.0, floor(n / 256.0) / 255.0, 0.0);
    gl_FragColor = vec4(rect.rg, texture2D(tex, v_coords).b, 1.0);
}
"#;

/// Stripes 64 canvas px apart, counted from the rect's top-left corner, and
/// the rect's width in blue: a rect that moves under a still view moves them.
const RECT_STRIPES: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
uniform vec4 u_canvas_rect;
void main() {
    vec2 from_corner = v_coords * size + u_camera - u_canvas_rect.xy;
    vec2 s = step(0.5, fract(from_corner / 64.0));
    gl_FragColor = vec4(s, mod(u_canvas_rect.z, 256.0) / 255.0, 1.0);
}
"#;

/// [`RECT_STRIPES`] as a texture shader.
const TEXTURED_RECT_STRIPES: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform vec2 u_camera;
uniform vec2 u_output_size;
uniform vec4 u_canvas_rect;
void main() {
    vec2 from_corner = v_coords * u_output_size + u_camera - u_canvas_rect.xy;
    vec2 s = step(0.5, fract(from_corner / 64.0));
    gl_FragColor = vec4(s, mod(u_canvas_rect.z, 256.0) / 255.0, texture2D(tex, v_coords).a);
}
"#;

/// Stripes fixed to the canvas, the rect unread.
const STRIPES: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
void main() {
    vec2 canvas = v_coords * size + u_camera;
    gl_FragColor = vec4(step(0.5, fract(canvas.x / 64.0)), 0.0, 0.0, 1.0);
}
"#;

/// [`STRIPES`] as a texture shader.
const TEXTURED_STRIPES: &str = r#"
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform vec2 u_camera;
uniform vec2 u_output_size;
void main() {
    vec2 canvas = v_coords * u_output_size + u_camera;
    gl_FragColor = vec4(step(0.5, fract(canvas.x / 64.0)), 0.0, 0.0, texture2D(tex, v_coords).a);
}
"#;

/// One colour from the rect's left, top and width.
const RECT_FILL: &str = r#"
precision highp float;
uniform vec4 u_canvas_rect;
void main() {
    gl_FragColor = vec4(mod(u_canvas_rect.xyz, 256.0) / 255.0, 1.0);
}
"#;

const PARALLAX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/extras/wallpapers/textured/parallax.glsl"
);

/// A `[canvas]` of `size` with nothing drawn at its border, so the background
/// shows everywhere.
fn canvas(size: &str) -> String {
    format!("[canvas]\nsize = {size}\nvoid = false\n\n[canvas.outline]\nopacity = 0.0\n")
}

/// `source` written to `dir`, as a `type = "shader"` table sampling `texture`
/// when there is one.
fn shader_table(dir: &Path, source: &str, texture: Option<&Path>) -> String {
    let path = dir.join("background.glsl");
    std::fs::write(&path, source).unwrap();
    let mut table = format!("type = \"shader\"\npath = \"{}\"\n", path.display());
    if let Some(texture) = texture {
        table += &format!("texture = \"{}\"\n", texture.display());
    }
    table
}

/// A `w`x`h` opaque image in `dir`, each texel `colour(x, y)`.
fn write_image(
    dir: &Path,
    name: &str,
    (w, h): (u32, u32),
    colour: impl Fn(u32, u32) -> [u8; 3],
) -> PathBuf {
    let path = dir.join(name);
    RgbaImage::from_fn(w, h, |x, y| {
        let [r, g, b] = colour(x, y);
        Rgba([r, g, b, 255])
    })
    .save(&path)
    .unwrap();
    path
}

/// A fixture with a renderer and one output, `background` as its
/// `[background]` table and `extra` after it. `None` when this machine has no
/// EGL.
fn scene(background: &str, extra: &str) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("canvas rect uniform")?;
    let mut f = Fixture::with_config(config(&format!(
        "[background]\n{background}\n\
         [decorations]\n\
         default_mode = \"client\"\n\
         border_width = 0\n\
         shadow = false\n\
         \n\
         {extra}"
    )));
    f.skip_baseline_check();
    let output = f.add_output(1, OUTPUT);
    gl::install(&mut f, renderer);
    Some((f, output))
}

fn teardown(mut f: Fixture, outputs: &[&Output]) {
    for output in outputs {
        f.state().render.remove_output(&output.name());
    }
    gl::uninstall(&mut f);
}

fn view(f: &mut Fixture, camera: (f64, f64)) {
    park_view(f, Point::from(camera), 1.0);
    f.state().update_output_from_camera();
}

/// A window `size` on its own client, its top-left at `at`.
fn window_at(f: &mut Fixture, app_id: &str, size: (u16, u16), at: (i32, i32)) {
    let client = f.add_client();
    super::map_window(f, client, app_id, size);
    let window = window_by_app_id(f, app_id).unwrap();
    f.state().map_window(window, at, false);
    tick_until_settled(f);
}

/// `msg move` of the window `app_id`, its centre to the rule point `to`.
fn msg_move(f: &mut Fixture, app_id: &str, to: (i64, i64)) {
    let window = window_by_app_id(f, app_id).unwrap();
    let id = f.state().stage.id_of(&window).unwrap().0;
    crate::ipc::dispatch(
        Request::Move {
            window: Some(WindowSelector::Id(id)),
            to: Some(to),
        },
        f.state(),
    )
    .unwrap();
}

/// One frame of `output` the way a backend draws it: the background prepared,
/// the frame composed and read back, and the view it drew recorded. Returns
/// the picture and the commit of the frame's shader background.
fn draw(f: &mut Fixture, output: &Output) -> (RgbaImage, Option<CommitCounter>) {
    crate::render::prepare_background_frame(f.state(), output, Instant::now());
    let size = output.current_mode().unwrap().size;
    let mut backend = f.state().backend.take().expect("renderer installed");
    let (bytes, commit) = {
        let renderer = backend.renderer();
        let elements = crate::render::compose_frame(f.state(), renderer, output, Vec::new());
        let commit = elements.iter().find_map(|e| match e {
            OutputRenderElements::Background(bg) => Some(bg.current_commit()),
            OutputRenderElements::TileBg(bg) => Some(bg.current_commit()),
            _ => None,
        });
        let refs: Vec<&OutputRenderElements> = elements.iter().collect();
        let bytes = crate::render::render_elements_to_rgba(
            renderer,
            Size::<i32, Physical>::from((size.w, size.h)),
            Scale::from(1.0),
            &refs,
        );
        (bytes, commit)
    };
    f.state().backend = Some(backend);
    let (camera, zoom) = f.state().world_view(output);
    {
        let mut os = output_state(output);
        os.last_rendered_camera = camera;
        os.last_rendered_zoom = zoom;
    }
    let img = RgbaImage::from_raw(
        size.w as u32,
        size.h as u32,
        bytes.expect("render the frame"),
    );
    (img.unwrap(), commit)
}

/// A canvas screenshot of the output-sized region at `at`, in tiles of at most
/// `tile` px a side.
fn screenshot(f: &mut Fixture, at: (i32, i32), tile: i32) -> RgbaImage {
    let region = CanvasRect::new(at.into(), (i32::from(OUTPUT.0), i32::from(OUTPUT.1)).into());
    let mut backend = f.state().backend.take().expect("renderer installed");
    let img =
        crate::render::render_region(f.state(), backend.renderer(), region, 1.0, true, None, tile);
    f.state().backend = Some(backend);
    img.expect("render the screenshot")
}

/// The rect a frame of [`RECT_BANDS`] shows: left, top, width, height.
fn drawn_rect(img: &RgbaImage) -> [i32; 4] {
    std::array::from_fn(|band| {
        let x = img.width() * (2 * band as u32 + 1) / 8;
        let p = img.get_pixel(x, img.height() / 2);
        i32::from(i16::from_le_bytes([p[0], p[1]]))
    })
}

/// `f`'s canvas rect at the time of the call, as [`drawn_rect`] reads it.
fn current_rect(f: &mut Fixture) -> [i32; 4] {
    let b = f.state().canvas_bounds().expect("a sized canvas");
    [b.left, b.top, b.right - b.left, b.bottom - b.top].map(|v| v as i32)
}

/// `source` draws the rect of a fixed size, of the windows' box, and zero on
/// an infinite canvas.
fn assert_draws_the_rect(source: &str, textured: bool) {
    let temp = TempDir::new();
    let texture =
        textured.then(|| write_image(temp.path(), "blue.png", (4, 4), |_, _| [0, 0, 255]));
    let background = shader_table(temp.path(), source, texture.as_deref());
    for (size, want) in [
        ("[400, 300]", [-200, -150, 400, 300]),
        ("\"windows\"", [988, -52, 624, 324]),
        ("\"infinite\"", [0, 0, 0, 0]),
    ] {
        let Some((mut f, output)) = scene(&background, &canvas(size)) else {
            return;
        };
        if size == "\"windows\"" {
            window_at(&mut f, "w", (600, 300), (1000, -40));
        }
        view(&mut f, (-2000.0, -2000.0));

        let (img, _) = draw(&mut f, &output);

        assert_eq!(drawn_rect(&img), want, "size = {size}");
        if textured {
            assert_eq!(
                img.get_pixel(0, 0)[2],
                255,
                "size = {size}: the image is bound"
            );
        }
        teardown(f, &[&output]);
    }
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_shader_draws_the_canvas_rect() {
    let _gl = gl::lock();
    assert_draws_the_rect(RECT_BANDS, false);
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_texture_shader_draws_the_canvas_rect() {
    let _gl = gl::lock();
    assert_draws_the_rect(TEXTURED_RECT_BANDS, true);
}

/// Under the windows' box, `msg move` of a window off the view moves the box
/// under a still camera: the next frame draws the new rect, and a background
/// that does not read the rect is not redrawn by it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_box_moved_under_a_still_view_redraws_only_a_background_that_reads_it() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    for (source, reads) in [(RECT_BANDS, true), (STRIPES, false)] {
        let background = shader_table(temp.path(), source, None);
        let Some((mut f, output)) = scene(&background, &canvas("\"windows\"")) else {
            return;
        };
        window_at(&mut f, "w", (100, 50), (1000, 0));
        view(&mut f, (0.0, 0.0));
        let (before, commit) = draw(&mut f, &output);
        let rect_before = current_rect(&mut f);
        let camera = output_state(&output).camera;

        msg_move(&mut f, "w", (3050, -25));
        assert_eq!(
            output_state(&output).camera,
            camera,
            "test setup: a still camera"
        );
        assert_ne!(
            current_rect(&mut f),
            rect_before,
            "test setup: the box moved"
        );
        let (after, moved_commit) = draw(&mut f, &output);

        if reads {
            assert_eq!(drawn_rect(&before), rect_before, "the first frame");
            assert_eq!(
                drawn_rect(&after),
                current_rect(&mut f),
                "the frame after the move"
            );
            assert_ne!(moved_commit, commit, "the move damages the background");
        } else {
            assert_eq!(
                moved_commit, commit,
                "a background without the rect keeps its commit"
            );
            assert!(after == before, "and its picture");
        }
        teardown(f, &[&output]);
    }
}

/// The rect moves under a still view, and a screenshot in tiles taken before
/// the next live frame draws what that frame draws. Taken before it, the
/// program the capture shares with the live frame still holds the old rect.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_screenshot_in_tiles_draws_the_rect_the_next_frame_draws() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let image = write_image(temp.path(), "white.png", (4, 4), |_, _| [255, 255, 255]);
    for (source, texture) in [
        (RECT_STRIPES, None),
        (TEXTURED_RECT_STRIPES, Some(image.as_path())),
    ] {
        let background = shader_table(temp.path(), source, texture);
        let Some((mut f, output)) = scene(&background, &canvas("\"windows\"")) else {
            return;
        };
        window_at(&mut f, "w", (100, 50), (1000, 0));
        view(&mut f, (0.0, 0.0));
        let (before, _) = draw(&mut f, &output);

        msg_move(&mut f, "w", (1066, -25));
        let shot = screenshot(&mut f, (0, 0), 128);
        let (after, _) = draw(&mut f, &output);

        let what = if texture.is_some() {
            "textured"
        } else {
            "plain"
        };
        assert!(
            before != after,
            "test setup, {what}: the stripes moved with the rect"
        );
        assert!(
            shot == after,
            "{what}: the screenshot draws the frame's rect"
        );
        teardown(f, &[&output]);
    }
}

/// A bake pans one picture 1:1, which a rect moving without the camera cannot
/// live in, so a shader reading the rect renders live. The same stripes
/// without it are baked.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_shader_reading_the_rect_is_never_baked() {
    let _gl = gl::lock();
    let Some(rect_baked) = baked("canvas rect bake", RECT_STRIPES) else {
        return;
    };
    let Some(control_baked) = baked("camera-only bake", STRIPES) else {
        return;
    };
    assert!(!rect_baked, "a shader reading the rect renders live");
    assert!(control_baked, "the camera-only shader is baked");
}

/// A frosted window on an 800x600 output, canvas x 0 to 300, and a plain one
/// far off at `far_x`, under the windows' box and a background coloured by
/// the rect.
fn frost_scene(dir: &Path, far_x: i32) -> Option<(Fixture, Output)> {
    let renderer = gl::surfaceless_renderer("canvas rect frost")?;
    let toml = format!(
        "[background]\n{}\n\
         [effects]\n\
         blur_radius = 5\n\
         blur_strength = 1.5\n\
         animate_blur_fps = 0\n\
         \n\
         [decorations]\n\
         default_mode = \"client\"\n\
         border_width = 0\n\
         corner_radius = 0\n\
         shadow = false\n\
         \n\
         {}\n\
         [[window_rules]]\n\
         app_id = \"frosted\"\n\
         blur = true\n",
        shader_table(dir, RECT_FILL, None),
        canvas("\"windows\""),
    );
    let mut f = Fixture::with_config(config(&toml));
    f.skip_baseline_check();
    let output = f.add_output(1, (800, 600));
    install_with_blur(&mut f, renderer);
    let client = f.add_client();
    let ghost = solid_bgra(300, 200, [0, 0, 0, 1], false);
    map_window_shm(&mut f, client, "frosted", (300, 200), (300, 200), &ghost);
    let frosted = window_by_app_id(&mut f, "frosted").unwrap();
    f.state().map_window(frosted, (0, -100), false);
    window_at(&mut f, "far", (300, 200), (far_x, -100));
    view(&mut f, (-250.0, -300.0));
    Some((f, output))
}

/// With `animate_blur_fps = 0` a background drawing new content does not
/// re-sample the frost; a rect that moves under a still camera must, as a
/// scene that started with that rect draws it.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_frost_follows_a_rect_the_background_reads_under_a_still_camera() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let Some((mut left, left_output)) = frost_scene(temp.path(), -3000) else {
        return;
    };
    let (far_left, _) = draw(&mut left, &left_output);
    uninstall_with_blur(&mut left, &left_output);

    let Some((mut f, output)) = frost_scene(temp.path(), 3000) else {
        return;
    };
    // Past the frost's first frames, which re-sample it whatever changed.
    for _ in 0..3 {
        draw(&mut f, &output);
    }
    let (far_right, _) = draw(&mut f, &output);
    assert_ne!(
        far_right.get_pixel(400, 300),
        far_left.get_pixel(400, 300),
        "test setup: the two boxes frost the window differently"
    );

    msg_move(&mut f, "far", (-2850, 0));
    let (moved, _) = draw(&mut f, &output);
    assert!(moved == far_left, "the box moved under a still camera");

    uninstall_with_blur(&mut f, &output);
}

/// Every path that draws a background program draws a whole picture, from a
/// shader that reads the rect and from one that does not: the live frame on
/// two outputs, a canvas screenshot in tiles, and a baked shader's live
/// element far out.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn every_path_draws_a_shader_with_or_without_the_rect() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let image = write_image(temp.path(), "white.png", (4, 4), |_, _| [255, 255, 255]);
    for (what, source, texture, cache_shader) in [
        ("rect", RECT_STRIPES, None, false),
        ("no rect", STRIPES, None, false),
        (
            "textured rect",
            TEXTURED_RECT_STRIPES,
            Some(image.as_path()),
            false,
        ),
        (
            "textured no rect",
            TEXTURED_STRIPES,
            Some(image.as_path()),
            false,
        ),
        ("cache_shader rect", RECT_STRIPES, None, true),
        ("cache_shader no rect", STRIPES, None, true),
    ] {
        let mut background = shader_table(temp.path(), source, texture);
        if cache_shader {
            background += "cache_shader = true\n";
        }
        let Some((mut f, first)) = scene(&background, &canvas("[400, 300]")) else {
            return;
        };
        let second = f.add_output(2, OUTPUT);

        for output in [&first, &second] {
            let (img, _) = draw(&mut f, output);
            assert!(
                img.pixels().all(|p| p[3] == 255),
                "{what}: every pixel of {} drawn",
                output.name()
            );
        }
        let shot = screenshot(&mut f, (-150, -100), 128);
        assert!(
            shot.pixels().all(|p| p[3] == 255),
            "{what}: every screenshot pixel drawn"
        );
        if cache_shader && source == STRIPES {
            let active = f.state().active_output().unwrap();
            assert!(
                f.state()
                    .render
                    .cached_shader_chunks
                    .contains_key(&active.name()),
                "test setup: {what} is baked"
            );
            view(&mut f, (1e17, -1e17));
            let (img, _) = draw(&mut f, &active);
            assert!(
                img.pixels().all(|p| p[3] == 255),
                "{what}: every pixel drawn live far out"
            );
        }
        teardown(f, &[&first, &second]);
    }
}

fn is_red(p: Rgba<u8>) -> bool {
    p[0] > 200 && p[1] < 55 && p[2] < 55
}

fn is_blue(p: Rgba<u8>) -> bool {
    p[0] < 55 && p[1] < 55 && p[2] > 200
}

/// The shipped parallax wallpaper slides one picture, red on its left half and
/// blue on its right, across a canvas 2000 wide. The camera rule keeps the
/// view's centre on the canvas, so the slide ends with the centre on an edge:
/// there the view's centre shows red at the left edge and blue at the right,
/// half a viewport short of an edge the picture is still sliding, the canvas's
/// middle shows the picture's middle, and past the edge the view shows what the
/// edge shows. With no canvas the picture sits centred, and stays put as the
/// view pans.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_parallax_example_slides_one_picture_across_the_canvas() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let image = write_image(temp.path(), "halves.png", (64, 32), |x, _| {
        if x < 32 { [255, 0, 0] } else { [0, 0, 255] }
    });
    let background = format!(
        "type = \"shader\"\npath = \"{PARALLAX}\"\ntexture = \"{}\"\n",
        image.display()
    );
    let centre_row = |img: &RgbaImage| -> Vec<Rgba<u8>> {
        (0..img.width())
            .map(|x| *img.get_pixel(x, img.height() / 2))
            .collect()
    };
    let centred = |row: &[Rgba<u8>]| {
        row[..140].iter().all(|p| is_red(*p)) && row[180..].iter().all(|p| is_blue(*p))
    };

    let Some((mut f, output)) = scene(&background, &canvas("[2000, 400]")) else {
        return;
    };
    // The view's centre at canvas x, its top-left half the 320 x 200 view back.
    let centred_on = |f: &mut Fixture, x: f64| {
        view(f, (x - 160.0, -100.0));
        draw(f, &output).0
    };
    let left_edge = centred_on(&mut f, -1000.0);
    let short_of_left_edge = centred_on(&mut f, -840.0);
    let middle = centred_on(&mut f, 0.0);
    let right_edge = centred_on(&mut f, 1000.0);
    let past = centred_on(&mut f, 5160.0);
    assert!(
        is_red(*left_edge.get_pixel(160, 100)),
        "the left edge shows the left half"
    );
    assert!(
        is_blue(*right_edge.get_pixel(160, 100)),
        "the right edge shows the right half"
    );
    assert!(
        short_of_left_edge != left_edge,
        "half a viewport short of the edge the picture is still sliding"
    );
    assert!(centred(&centre_row(&middle)), "the middle shows the middle");
    assert!(
        past == right_edge,
        "past the edge the view shows what the edge shows"
    );
    teardown(f, &[&output]);

    let Some((mut f, output)) = scene(&background, &canvas("\"infinite\"")) else {
        return;
    };
    view(&mut f, (0.0, 0.0));
    let (still, _) = draw(&mut f, &output);
    view(&mut f, (3000.0, -700.0));
    let (panned, _) = draw(&mut f, &output);
    assert!(
        centred(&centre_row(&still)),
        "no canvas: the picture is centred"
    );
    assert!(panned == still, "no canvas: the picture stays put");
    teardown(f, &[&output]);
}

/// The shipped parallax wallpaper follows the zoom a little: with the view's
/// centre on the canvas's left edge the picture's left edge is at the screen's
/// left edge, so where its red half ends on screen measures the picture's size.
/// The 64 x 32 picture is drawn 1.3 times the covering size, 520 px wide on
/// the 320 x 200 screen at zoom 1, so red ends at 260; zoomed out to half it is
/// 1.3 * 0.5^0.2 times, 453 px wide, and red ends at 226.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn the_parallax_example_is_drawn_smaller_zoomed_out() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let image = write_image(temp.path(), "halves.png", (64, 32), |x, _| {
        if x < 32 { [255, 0, 0] } else { [0, 0, 255] }
    });
    let background = format!(
        "type = \"shader\"\npath = \"{PARALLAX}\"\ntexture = \"{}\"\n",
        image.display()
    );
    let Some((mut f, output)) = scene(&background, &canvas("[2000, 400]")) else {
        return;
    };
    let mut red_ends_at = |zoom: f64| {
        let (w, h) = (f64::from(OUTPUT.0) / zoom, f64::from(OUTPUT.1) / zoom);
        park_view(&mut f, Point::from((-1000.0 - w / 2.0, -h / 2.0)), zoom);
        f.state().update_output_from_camera();
        let img = draw(&mut f, &output).0;
        (0..img.width())
            .find(|&x| is_blue(*img.get_pixel(x, img.height() / 2)))
            .expect("the blue half is on screen") as i32
    };
    let at_full = red_ends_at(1.0);
    let at_half = red_ends_at(0.5);
    assert!((at_full - 260).abs() <= 2, "zoom 1 draws red to {at_full}");
    assert!(
        (at_half - 226).abs() <= 2,
        "zoom 0.5 draws red to {at_half}"
    );
    teardown(f, &[&output]);
}

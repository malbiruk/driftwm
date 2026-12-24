//! The state file's text and the `state` reply, whole, for one fixed state:
//! every line and key a script reads, in order, with each number's rounding.

use std::time::{Duration, Instant};

use smithay::utils::Point;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

use super::client::ClientId;
use super::real::TempDir;
use super::{Fixture, adopt_last_configure, config, map_top_layer, window_by_app_id};
use crate::ipc::dispatch;
use crate::ipc::protocol::Request;
use crate::state::{HomeReturn, output_state};

const CONFIG: &str = r#"
[decorations]
border_width = 4

[[layer_rules]]
namespace = "widget"
position = [300, -200]
"#;

const STATE_FILE: &str = r#"x=20
y=-1494
zoom=0.765
layout=English (US)
layout_short=us
caps_lock=off
num_lock=on
saved_x=788
saved_y=-417
saved_zoom=1.234
windows=[{"id":0,"app_id":"term","title":"say \"hi\"","position":[0,0],"size":[408,308],"is_focused":false,"is_widget":false,"suspended":false,"mode":"Normal","click_through":false,"pid":PID},{"id":1,"app_id":"filled","title":"Filled","position":[0,-349],"size":[1904,366],"is_focused":false,"is_widget":false,"suspended":false,"mode":"Fill","click_through":false,"pid":PID}]
layers=panel
canvas_layers=[{"app_id":"widget","position":[300,-200],"size":[200,150]}]
outputs.HEADLESS-1.camera_x=19.6
outputs.HEADLESS-1.camera_y=-1494.5
outputs.HEADLESS-1.zoom=0.765
outputs.HEADLESS-1.pinned=[{"id":2,"app_id":"pinned","title":"Pinned","position":[-420,0],"size":[408,308],"click_through":false,"pid":PID}]
outputs.HEADLESS-2.camera_x=0.0
outputs.HEADLESS-2.camera_y=-0.0
outputs.HEADLESS-2.zoom=1.000
outputs.HEADLESS-2.fullscreen={"id":3,"app_id":"full","title":"Full","pid":PID}
"#;

const STATE_REPLY: &str = r#"{
  "Ok": {
    "State": {
      "camera": [
        19.633546364203994,
        -1494.4938698298647
      ],
      "zoom": 0.7654321,
      "canvas": {
        "mode": "Infinite"
      },
      "layout": "English (US)",
      "layout_short": "us",
      "caps_lock": false,
      "num_lock": true,
      "windows": [
        {
          "id": 0,
          "app_id": "term",
          "title": "say \"hi\"",
          "position": [
            0,
            0
          ],
          "size": [
            408,
            308
          ],
          "is_focused": false,
          "is_widget": false,
          "suspended": false,
          "mode": "Normal",
          "click_through": false,
          "pid": PID
        },
        {
          "id": 1,
          "app_id": "filled",
          "title": "Filled",
          "position": [
            0,
            -349
          ],
          "size": [
            1904,
            366
          ],
          "is_focused": false,
          "is_widget": false,
          "suspended": false,
          "mode": "Fill",
          "click_through": false,
          "pid": PID
        }
      ],
      "fullscreen": [
        {
          "id": 3,
          "output": "HEADLESS-2",
          "app_id": "full",
          "title": "Full",
          "pid": PID
        }
      ],
      "pinned": [
        {
          "id": 2,
          "output": "HEADLESS-1",
          "app_id": "pinned",
          "title": "Pinned",
          "position": [
            -420,
            0
          ],
          "size": [
            408,
            308
          ],
          "click_through": false,
          "pid": PID
        }
      ],
      "layers": [
        "panel"
      ],
      "canvas_layers": [
        {
          "app_id": "widget",
          "position": [
            300,
            -200
          ],
          "size": [
            200,
            150
          ]
        }
      ],
      "outputs": [
        {
          "name": "HEADLESS-1",
          "camera": [
            19.633546364203994,
            -1494.4938698298647
          ],
          "zoom": 0.7654321,
          "size": [
            1920,
            1080
          ],
          "active": true,
          "active_bookmark": null
        },
        {
          "name": "HEADLESS-2",
          "camera": [
            0.0,
            -0.0
          ],
          "zoom": 1.0,
          "size": [
            1280,
            720
          ],
          "active": false,
          "active_bookmark": null
        }
      ],
      "active_bookmark": null
    }
  }
}"#;

/// Map a 400×300 toplevel with `app_id` and `title`; returns its client surface.
fn map_titled(
    f: &mut Fixture,
    id: ClientId,
    app_id: &str,
    title: &str,
) -> wayland_client::protocol::wl_surface::WlSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id(app_id);
    window.set_title(title);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(400, 300);
    window.attach_new_buffer();
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    surface
}

/// Two outputs; a plain window titled with a quote, a filled one, one pinned
/// on the first output and one fullscreen on the second; a screen-space and a
/// canvas layer; a fractional view and a stored home return on the first.
fn fixed_state() -> Fixture {
    let mut f = Fixture::with_config(config(CONFIG));
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1280, 720));
    // Teardown is not what this pins.
    f.skip_baseline_check();
    let id = f.add_client();

    map_titled(&mut f, id, "term", r#"say "hi""#);
    let filled = map_titled(&mut f, id, "filled", "Filled");
    let window = window_by_app_id(&mut f, "filled").unwrap();
    f.state().fill_window(&window);
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &filled);
    map_titled(&mut f, id, "pinned", "Pinned");
    let window = window_by_app_id(&mut f, "pinned").unwrap();
    f.state().pin_window(&window).unwrap();
    map_titled(&mut f, id, "full", "Full");
    let window = window_by_app_id(&mut f, "full").unwrap();
    f.state().enter_fullscreen(&window, Some(second));
    map_top_layer(
        &mut f,
        id,
        "panel",
        (1920, 30),
        Some(Anchor::Top | Anchor::Left | Anchor::Right),
    );
    map_top_layer(&mut f, id, "widget", (200, 150), None);

    let mut os = output_state(&first);
    os.camera = Point::from((-1234.56, 789.01));
    os.camera_target = None;
    os.zoom = 0.7654321;
    os.zoom_target = None;
    os.zoom_animation_anchor = None;
    os.home_return = Some(HomeReturn {
        camera: Point::from((10.3, -20.7)),
        zoom: 1.2345,
        fullscreen_window: None,
    });
    drop(os);
    f
}

fn with_pid(text: &str) -> String {
    text.replace("PID", &std::process::id().to_string())
}

#[test]
fn the_state_file_and_the_state_reply_for_a_fixed_state() {
    let dir = TempDir::new();
    let mut f = fixed_state();

    f.state().state_file.dir = Some(dir.path().to_path_buf());
    f.state().state_file.last_write = Instant::now() - Duration::from_secs(1);
    f.state().write_state_file_if_dirty();
    let text = std::fs::read_to_string(dir.path().join("state")).expect("state file");
    let reply = serde_json::to_string_pretty(&dispatch(Request::State, f.state())).unwrap();

    assert_eq!(text, with_pid(STATE_FILE));
    assert_eq!(reply, with_pid(STATE_REPLY));
}

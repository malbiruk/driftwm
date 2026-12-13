// Parallax — one picture spread across the whole canvas, like a phone wallpaper
// across its home screens. With the view's center on the canvas's left edge you
// see the picture's left part, on its right edge the right part, and the same
// from top to bottom, so the picture drifts slowly behind the windows as you
// pan. It never repeats; it needs a canvas size to know how far there is to
// travel.
//
//     [canvas]
//     size = [12000, 8000]
//
//     [background]
//     type = "shader"
//     path = "~/.config/driftwm/wallpapers/textured/parallax.glsl"
//     texture = "~/Pictures/your_image.png"
//
// `size = "windows"` works too, but that canvas is the box round your windows
// and anchors, so the picture also slides whenever a window moves the box's
// edge. With no size at all the picture stays centered and still.
//
// `tex` is the configured image. u_texture_size / u_output_size are the image's
// and the viewport's pixel sizes — texture shaders get no built-in `size`, and
// GLSL ES 1.0 has no textureSize(). Zoom is applied externally, so we work in
// canvas space: u_output_size is the viewport in canvas pixels at the current
// zoom, and sizing the picture from it alone would keep the picture the same
// size on screen at every zoom, so zooming out would look like the picture
// zooming in. u_zoom lets the picture follow the zoom a little instead, like a
// layer far behind the windows. u_canvas_rect is the canvas as left, top, width
// and height in canvas pixels, all zero when there is no canvas size.

precision highp float;

varying vec2 v_coords;         // Position on the screen, 0.0 to 1.0
uniform sampler2D tex;         // The configured image

uniform vec2 u_camera;         // Canvas position of the viewport's top-left corner
uniform vec2 u_output_size;    // Viewport size in canvas pixels
uniform vec2 u_texture_size;   // Image size in pixels
uniform vec4 u_canvas_rect;    // The canvas: left, top, width, height
uniform float u_zoom;          // Zoom level, 1.0 = 100%

// How much larger than the screen the picture is drawn at 100% zoom. The extra
// is what it slides through on the way across the canvas: at 1.3 the screen
// spans at most 77% of the picture's width and of its height. 1.0 fills the
// screen exactly and slides only along the axis where the image's shape leaves
// some over. Zooming out shrinks this, see DEPTH.
const float ROOM = 1.3;

// How strongly the picture follows the zoom. At 0.2 it shrinks about 13% on
// screen for every halving of the zoom (2^-0.2 = 0.87) and grows the same way
// zooming in. 0.0 keeps it the same size on screen at every zoom; higher values
// follow the zoom more, the way a layer nearer the windows would.
const float DEPTH = 0.2;

// The least the picture is ever enlarged. Zoomed far out, following the zoom
// would bring it under the screen's size and leave part of the screen bare;
// this keeps it covering the screen with a little left to slide through.
const float MIN_ROOM = 1.05;

void main() {
    vec2 view = u_output_size;

    // Scale the image to cover the viewport (cropping, never stretching), then
    // larger by ROOM, which follows the zoom by DEPTH. Measured in canvas
    // pixels, like the viewport.
    float room = max(ROOM * pow(u_zoom, DEPTH), MIN_ROOM);
    vec2 picture = u_texture_size
        * max(view.x / u_texture_size.x, view.y / u_texture_size.y) * room;

    // How far across the canvas the view's center has come, per axis: 0 on the
    // canvas's left (top) edge, 1 on its right (bottom) edge. Panning and
    // zooming keep the view's center on the canvas, so at rest against an edge
    // half the view hangs outside it, and this still spans the whole slide.
    // Clamped, since a bookmark or a jump to a window can land the center
    // outside the canvas.
    vec2 center = u_camera + view * 0.5;
    vec2 progress = clamp((center - u_canvas_rect.xy) / max(u_canvas_rect.zw, 1.0), 0.0, 1.0);

    // With no canvas size the rect is all zero: keep the picture centered.
    progress = mix(vec2(0.5), progress, step(1.0, u_canvas_rect.zw));

    // Move the picture by the same share of its extra size, then look up the
    // pixel under this point of the screen.
    vec2 offset = progress * (picture - view);
    vec2 uv = (offset + v_coords * view) / picture;

    gl_FragColor = vec4(texture2D(tex, uv).rgb, 1.0);
}

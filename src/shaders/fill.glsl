// fill.glsl — a solid colour over the whole element, its corners rounded with
// the same smoothstep falloff corner_clip.glsl gives a window's corners.
// Distances are in shader-logical units (`v_coords * size`); u_aa_scale converts
// them to output pixels, keeping the anti-aliasing band one pixel wide.
precision highp float;
varying vec2 v_coords;
uniform float alpha;
uniform vec2 size;
uniform vec4 u_corner_radius;  // (top_left, top_right, bottom_right, bottom_left)
uniform float u_aa_scale;      // output pixels per shader-logical unit
uniform vec4 u_color;          // premultiplied

float corner_alpha(vec2 coords, vec4 r) {
    vec2 center;
    float radius;
    if (coords.x < r.x && coords.y < r.x) {
        radius = r.x;
        center = vec2(radius, radius);
    } else if (size.x - r.y < coords.x && coords.y < r.y) {
        radius = r.y;
        center = vec2(size.x - radius, radius);
    } else if (size.x - r.z < coords.x && size.y - r.z < coords.y) {
        radius = r.z;
        center = vec2(size.x - radius, size.y - radius);
    } else if (coords.x < r.w && size.y - r.w < coords.y) {
        radius = r.w;
        center = vec2(radius, size.y - radius);
    } else {
        return 1.0;
    }
    float dist = distance(coords, center);
    float t = clamp((dist - radius) * u_aa_scale + 0.5, 0.0, 1.0);
    return 1.0 - t * t * (3.0 - 2.0 * t);
}

void main() {
    gl_FragColor = u_color * corner_alpha(v_coords * size, u_corner_radius) * alpha;
}

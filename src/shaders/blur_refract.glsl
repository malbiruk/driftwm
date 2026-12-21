//_DEFINES_
precision highp float;
varying vec2 v_coords;
uniform sampler2D tex;
uniform float alpha;
uniform vec2 u_texel;
uniform vec2 u_live_min;
uniform vec2 u_live_max;
uniform float u_depth;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

// The frost already carries the surface's shape in its alpha; past the live
// extent there is no surface.
float cover(vec2 uv) {
    if (any(lessThan(uv, u_live_min)) || any(greaterThan(uv, u_live_max))) {
        return 0.0;
    }
    return texture2D(tex, uv).a;
}

void main() {
    vec4 own = texture2D(tex, v_coords);
    if (own.a <= 0.0) {
        gl_FragColor = vec4(0.0);
        return;
    }

    // Probe rings around the pixel: the uncovered share says how close the
    // edge is, the covered directions point inward.
    vec2 inward = vec2(0.0);
    float covered = 0.0;
    for (int ring = 1; ring <= 4; ring++) {
        float reach = u_depth * float(ring) / 4.0;
        for (int i = 0; i < 8; i++) {
            float a = float(i) * 0.7853982;
            vec2 dir = vec2(cos(a), sin(a));
            float c = cover(v_coords + dir * reach * u_texel);
            inward += dir * c;
            covered += c;
        }
    }

    // Glass is thickest at its rim: bend most there, nothing a band inward.
    float rim = clamp(2.0 * (1.0 - covered / 32.0), 0.0, 1.0);
    vec2 n = length(inward) > 0.0001 ? normalize(inward) : vec2(0.0);
    vec2 uv = v_coords + n * rim * rim * u_depth * u_texel;

    vec4 seen = texture2D(tex, clamp(uv, u_live_min, u_live_max));
    vec3 rgb = seen.a > 0.0 ? seen.rgb / seen.a : own.rgb / own.a;
    gl_FragColor = vec4(rgb * own.a, own.a) * alpha;
}

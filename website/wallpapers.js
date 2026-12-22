// Fragment shaders for the ground, keyed by the wallpaper radio values.
const SHADERS = {
  // src/shaders/dot_grid.glsl
  dot_grid: `// Dot grid background — evenly spaced dots that scroll with the canvas.
// Zoom is handled externally (RescaleRenderElement) — shader works in canvas space.
// Edit colors, spacing, and dot size directly here.
precision highp float;

varying vec2 v_coords;
uniform vec2 size;

uniform vec2 u_camera;

// --- Tweak these ---
const vec4 BG_COLOR = vec4(0.92156863, 0.92156863, 0.92941176, 1.0);
const vec4 DOT_COLOR = vec4(0.46666667, 0.46274510, 0.48235294, 1.0);
const float DOT_SPACING = 80.0; // canvas pixels between dots
const float DOT_RADIUS = 1.0; // dot radius in canvas pixels
// -------------------

void main() {
    // Screen pixel position -> canvas position
    vec2 screen_pixel = v_coords * size;
    vec2 canvas_pos = screen_pixel + mod(u_camera, DOT_SPACING);

    // Distance to nearest grid intersection point
    vec2 grid = mod(canvas_pos, DOT_SPACING);
    vec2 dist = min(grid, DOT_SPACING - grid);
    float d = length(dist);

    float dot_alpha = 1.0 - smoothstep(DOT_RADIUS - 0.5, DOT_RADIUS + 0.5, d);

    gl_FragColor = mix(BG_COLOR, DOT_COLOR, dot_alpha);
}
`,

  // extras/wallpapers/static/compass_grid.glsl
  compass_grid: `// Compass dot grid — white dots over a directional color gradient.
// Background hue shifts by cardinal direction from the canvas origin:
//   North → blue, South → red, East → yellow, West → green.
// Diagonals are natural blends (NE = teal-ish, SW = orange-ish, etc.).
// Helps you feel where you are on the infinite canvas.
// Zoom is handled externally (RescaleRenderElement) — shader works in canvas space.
precision highp float;

varying vec2 v_coords;
uniform vec2 size;

uniform vec2 u_camera;

// --- Tweak these ---
const vec4 DOT_COLOR = vec4(1.0, 1.0, 1.0, 1.0);
const float DOT_SPACING = 80.0; // canvas pixels between dots
const float DOT_RADIUS = 1.0;   // dot radius in canvas pixels

// How far (canvas pixels) before directional tint approaches full strength.
const float GRADIENT_SCALE = 1000.0;

// How strong the directional tint is (0.0 = invisible, 1.0 = vivid).
const float TINT_STRENGTH = 0.45;

// Base dark color at the origin
const vec3 BASE_COLOR = vec3(0.06, 0.06, 0.08);

// Radial brightness waves — concentric ripples from the origin.
const float WAVE_PERIOD = 2000.0;   // pixels between wave peaks
const float WAVE_STRENGTH = 0.035;  // brightness swing (keep subtle)

// Cardinal direction colors (blend naturally at diagonals)
const vec3 NORTH_COLOR = vec3(0.2, 0.35, 0.9);  // blue
const vec3 SOUTH_COLOR = vec3(0.9, 0.2, 0.2);   // red
const vec3 EAST_COLOR  = vec3(0.9, 0.8, 0.15);  // yellow
const vec3 WEST_COLOR  = vec3(0.15, 0.8, 0.3);  // green
// -------------------

void main() {
    // Canvas position: size is the visible canvas area, u_camera is the offset
    vec2 canvas_pos = v_coords * size + u_camera;

    // --- Directional color gradient ---
    // Sigmoid: maps (-inf, inf) -> (-1, 1) smoothly
    vec2 norm = canvas_pos / (GRADIENT_SCALE + abs(canvas_pos));

    // Cardinal weights (each 0 to 1)
    float north = max(-norm.y, 0.0);
    float south = max( norm.y, 0.0);
    float east  = max( norm.x, 0.0);
    float west  = max(-norm.x, 0.0);

    vec3 tint = north * NORTH_COLOR
              + south * SOUTH_COLOR
              + east  * EAST_COLOR
              + west  * WEST_COLOR;

    // Radial brightness waves (concentric rings from origin)
    float dist = length(canvas_pos);
    float wave_phase = mod(dist, WAVE_PERIOD);
    float wave = sin(wave_phase / WAVE_PERIOD * 6.2832) * WAVE_STRENGTH;

    vec3 bg = BASE_COLOR + tint * TINT_STRENGTH + wave;

    // --- Dot grid ---
    vec2 canvas_mod = mod(canvas_pos, DOT_SPACING);
    vec2 dist_to_dot = min(canvas_mod, DOT_SPACING - canvas_mod);
    float d = length(dist_to_dot);
    float dot_alpha = 1.0 - smoothstep(DOT_RADIUS - 0.5, DOT_RADIUS + 0.5, d);

    gl_FragColor = vec4(mix(bg, DOT_COLOR.rgb, dot_alpha), 1.0);
}
`,

  // extras/wallpapers/static/pink_cloud.glsl
  pink_cloud: `// Dreamy shoegaze — soft hazy pink wash, Loveless vibes
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;

vec2 hash2(vec2 p) {
    p = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
    return fract(sin(p) * 43758.5453);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    vec2 a = hash2(i);
    vec2 b = hash2(i + vec2(1.0, 0.0));
    vec2 c = hash2(i + vec2(0.0, 1.0));
    vec2 d = hash2(i + vec2(1.0, 1.0));
    return mix(mix(a.x, b.x, f.x), mix(c.x, d.x, f.x), f.y);
}

// Soft FBM — only 3 octaves for blurry, dreamy feel
float fbm(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 3; i++) {
        v += a * noise(p);
        p = rot * p * 2.0;
        a *= 0.5;
    }
    return v;
}

void main() {
    // Large scale = big soft shapes
    vec2 canvas = (v_coords * size + u_camera) * 0.004;

    // Gentle warp — just enough to feel organic, not chaotic
    float wx = fbm(canvas + vec2(0.0, 0.0));
    float wy = fbm(canvas + vec2(5.2, 1.3));
    vec2 warped = canvas + vec2(wx, wy) * 1.2;

    // Two soft layers for color blending
    float f1 = fbm(warped);
    float f2 = fbm(warped * 0.7 + vec2(3.3, 7.1));

    // Full sunset range: peach/orange → pink → lavender/purple
    vec3 peach      = vec3(0.95, 0.75, 0.65);  // warm orange end
    vec3 salmon     = vec3(0.90, 0.65, 0.68);  // warm pink
    vec3 rose       = vec3(0.85, 0.62, 0.72);  // true pink center
    vec3 lavender   = vec3(0.75, 0.60, 0.80);  // cool purple end
    vec3 mauve      = vec3(0.68, 0.52, 0.75);  // deeper purple

    // Smooth blend — full orange-to-purple sweep
    vec3 col = mix(peach, lavender, f1);
    col = mix(col, rose, f2 * 0.6);
    col = mix(col, salmon, smoothstep(0.45, 0.65, f1) * 0.5);
    col = mix(col, mauve, smoothstep(0.55, 0.75, f2) * 0.35);

    gl_FragColor = vec4(col, 1.0);
}
`,

  // extras/wallpapers/static/blue_drift.glsl
  blue_drift: `// Procedural marble/fluid background
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;

vec2 hash2(vec2 p) {
    p = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
    return fract(sin(p) * 43758.5453);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    vec2 a = hash2(i);
    vec2 b = hash2(i + vec2(1.0, 0.0));
    vec2 c = hash2(i + vec2(0.0, 1.0));
    vec2 d = hash2(i + vec2(1.0, 1.0));
    return mix(mix(a.x, b.x, f.x), mix(c.x, d.x, f.x), f.y);
}

float fbm(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 5; i++) {
        v += a * noise(p);
        p = rot * p * 2.0;
        a *= 0.5;
    }
    return v;
}

void main() {
    vec2 canvas = (v_coords * size + u_camera) * 0.01;

    float wx = fbm(canvas + vec2(0.0, 0.0));
    float wy = fbm(canvas + vec2(5.2, 1.3));
    float f = fbm(canvas + vec2(wx, wy) * 2.0);

    vec3 col;
    if (f < 0.35) {
        col = mix(vec3(0.05, 0.02, 0.3), vec3(0.1, 0.2, 0.6), f / 0.35);
    } else if (f < 0.65) {
        col = mix(vec3(0.1, 0.2, 0.6), vec3(0.0, 0.7, 0.65), (f - 0.35) / 0.3);
    } else {
        col = mix(vec3(0.0, 0.7, 0.65), vec3(0.5, 0.95, 0.4), (f - 0.65) / 0.35);
    }

    gl_FragColor = vec4(col, 1.0);
}
`,

  // extras/wallpapers/static/dark_sea.glsl
  dark_sea: `// Dark sea — mostly black with faint foam veins
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;

vec2 hash2(vec2 p) {
    p = vec2(dot(p, vec2(127.1, 311.7)), dot(p, vec2(269.5, 183.3)));
    return fract(sin(p) * 43758.5453);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    vec2 a = hash2(i);
    vec2 b = hash2(i + vec2(1.0, 0.0));
    vec2 c = hash2(i + vec2(0.0, 1.0));
    vec2 d = hash2(i + vec2(1.0, 1.0));
    return mix(mix(a.x, b.x, f.x), mix(c.x, d.x, f.x), f.y);
}

float fbm(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 5; i++) {
        v += a * noise(p);
        p = rot * p * 2.0;
        a *= 0.5;
    }
    return v;
}

// Ridge noise: sharp bright lines at noise transitions (like foam)
float ridge(vec2 p) {
    float v = 0.0;
    float a = 0.5;
    mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 5; i++) {
        float n = noise(p);
        // abs(n - 0.5) creates ridges at the 0.5 contour lines
        n = 1.0 - abs(n - 0.5) * 2.0;
        n = n * n; // sharpen the ridges
        v += a * n;
        p = rot * p * 2.0;
        a *= 0.5;
    }
    return v;
}

void main() {
    vec2 canvas = (v_coords * size + u_camera) * 0.008;

    // Gentle warp for organic feel
    float wx = fbm(canvas + vec2(4.1, 2.3));
    float wy = fbm(canvas + vec2(1.7, 8.2));
    vec2 warped = canvas + vec2(wx, wy) * 1.5;

    // Ridge noise for foam/vein patterns
    float r = ridge(warped);

    // Fine detail layer at higher frequency
    float detail = ridge(warped * 3.0 + vec2(3.3, 7.1));

    // Higher thresholds = sparser foam, same brightness
    float foam = smoothstep(0.55, 0.85, r) * 0.5
               + smoothstep(0.6, 0.9, detail) * 0.3;

    // Desaturated dark teal water with warm cream foam
    vec3 dark = vec3(0.18, 0.21, 0.24);
    vec3 mid  = vec3(0.23, 0.26, 0.29);
    vec3 foam_color = vec3(0.84, 0.81, 0.72);

    // Subtle depth variation in the dark areas
    float depth = fbm(canvas * 0.5);
    vec3 base = mix(dark, mid, depth * 0.4);

    vec3 col = mix(base, foam_color, foam);

    gl_FragColor = vec4(col, 1.0);
}
`,

  // extras/wallpapers/animated/dense_clouds.glsl
  dense_clouds: `// Dense clouds — stormy sky with gold sun backlighting
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
uniform float u_time;

float hash(vec2 p) {
    return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash(i),                  hash(i + vec2(1.0, 0.0)), f.x),
        mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x),
        f.y
    );
}

float fbm(vec2 p) {
    float sum = 0.0, amp = 0.5;
    mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 6; i++) {
        sum += amp * noise(p);
        p = rot * p * 2.0;
        amp *= 0.5;
    }
    return sum;
}

void main() {
    vec2 uv = (v_coords * size + u_camera) / 380.0;

    // Slow wind drift
    uv.x += u_time * 0.018;
    uv.y += u_time * 0.007;

    // Domain warp for organic billowing shapes
    float warpX = fbm(uv * 0.7 + vec2(0.0, u_time * 0.012));
    float warpY = fbm(uv * 0.8 + vec2(u_time * 0.010, 5.3));
    vec2 warped = uv + vec2(warpX - 0.5, warpY - 0.5) * 3.0;

    float cloud  = fbm(warped);
    float detail = fbm(warped * 2.5 + vec2(4.1, 2.3));
    float micro  = fbm(warped * 5.0 + vec2(1.7, 6.8));

    // Weighted sum of three frequency bands; micro adds fine edge detail
    float density = clamp(
        smoothstep(0.30, 0.68, cloud)  * 0.72 +
        smoothstep(0.38, 0.74, detail) * 0.22 +
        smoothstep(0.46, 0.80, micro)  * 0.10,
        0.0, 1.0
    );

    // Sun backlighting: glow is strongest on dense cloud edges
    float sunLight = fbm(warped * 1.2 + vec2(0.0, 1.5));
    float sunGlow  = smoothstep(0.55, 0.85, sunLight) * density * 0.55;

    vec3 sky        = vec3(0.157, 0.220, 0.392);
    vec3 stormGray  = vec3(0.157, 0.165, 0.235);
    vec3 midCloud   = vec3(0.322, 0.333, 0.455);
    vec3 brightEdge = vec3(0.639, 0.655, 0.745);
    vec3 sunColor   = vec3(0.980, 0.847, 0.600);

    vec3 col = mix(sky, stormGray, density);
    col = mix(col, midCloud,   smoothstep(0.28, 0.62, density));
    col = mix(col, brightEdge, smoothstep(0.58, 0.84, density) * 0.35);
    col = mix(col, sunColor,   sunGlow * 0.50);

    gl_FragColor = vec4(col, 1.0);
}
`,

  // extras/wallpapers/animated/acid_lava.glsl
  acid_lava: `// Acid lava — low-saturation ember veins over dark crust
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
uniform float u_time;

float hash(vec2 p) {
    return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash(i),                  hash(i + vec2(1.0, 0.0)), f.x),
        mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x),
        f.y
    );
}

float fbm(vec2 p) {
    float sum = 0.0, amp = 0.5;
    mat2 rot = mat2(0.80, 0.60, -0.60, 0.80);
    for (int i = 0; i < 5; i++) {
        sum += amp * noise(p);
        p = rot * p * 2.1;
        amp *= 0.5;
    }
    return sum;
}

void main() {
    vec2 uv = (v_coords * size + u_camera) / 260.0;
    vec2 drift = vec2(u_time * 0.07, -u_time * 0.04);

    float base   = fbm(uv * 1.1 + drift);
    float detail = fbm(uv * 2.2 - drift * 1.2 + vec2(base));
    // Higher frequency layer warped by base+detail to form crack-like veins
    float veins  = fbm(uv * 3.0 + vec2(detail, base) * 1.8 - vec2(0.0, u_time * 0.03));

    float molten = smoothstep(0.42, 0.68, base + detail * 0.35);
    // Thin bright lines at the 0.52 contour of the vein noise
    float cracks = 1.0 - smoothstep(0.08, 0.18, abs(veins - 0.52));
    float ember  = molten * (0.60 + cracks * 0.65);

    vec3 crust    = vec3(0.080, 0.050, 0.045);
    vec3 rock     = vec3(0.170, 0.095, 0.070);
    vec3 emberCol = vec3(0.640, 0.260, 0.120);
    vec3 hot      = vec3(0.920, 0.560, 0.220);

    vec3 col = mix(crust, rock, molten * 0.45);
    col += emberCol * ember * 0.65;
    col += hot * pow(ember, 2.2) * 0.30;

    gl_FragColor = vec4(col, 1.0);
}
`,

  // extras/wallpapers/animated/fast_smoke.glsl
  fast_smoke: `// Fast smoke — animated turbulent Catppuccin Mocha plumes
precision highp float;

varying vec2 v_coords;
uniform vec2 size;
uniform vec2 u_camera;
uniform float u_time;

// Single-component hash: avoids the second dot product since we never need .y
float hash(vec2 p) {
    return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}

float noise(vec2 p) {
    vec2 i = floor(p);
    vec2 f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(
        mix(hash(i),                  hash(i + vec2(1.0, 0.0)), f.x),
        mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x),
        f.y
    );
}

float fbm(vec2 p) {
    float sum = 0.0, amp = 0.5;
    mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
    for (int i = 0; i < 5; i++) {
        sum += amp * noise(p);
        p = rot * p * 2.1;
        amp *= 0.48;
    }
    return sum;
}

void main() {
    vec2 uv = (v_coords * size + u_camera) / 280.0;
    float t = u_time * 0.32;

    // Upward rise with lateral turbulence drift
    uv.y -= t * 0.85;
    float driftX = fbm(vec2(uv.y * 1.5, t * 1.2)) - 0.5;
    float driftY = fbm(vec2(uv.x * 1.3, t * 1.0)) - 0.5;
    uv.x += driftX * 0.28;
    uv.y += driftY * 0.15;

    float warp1 = fbm(uv * 1.6 + vec2( t * 0.50, -t * 0.42));
    float warp2 = fbm(uv * 2.0 - vec2( t * 0.45,  t * 0.38));

    // Triple-cascade domain warp for chaotic, non-repeating plumes
    vec2 q = vec2(
        fbm(uv + vec2(warp1 * 0.4, warp2 * 0.35)),
        fbm(uv + vec2(5.2, 1.3) + t * 0.15)
    );
    vec2 r = vec2(
        fbm(uv + 5.0 * q + vec2(1.7, 9.2) + t * 0.35),
        fbm(uv + 5.0 * q + vec2(8.3, 2.8) - t * 0.28)
    );
    float smoke = fbm(uv + 5.5 * r + t * 0.18);

    // Catppuccin Mocha grayscale ramp: crust → mantle → surface → overlay → subtext
    vec3 crust   = vec3(0.067, 0.067, 0.106);
    vec3 mantle  = vec3(0.118, 0.118, 0.180);
    vec3 surface = vec3(0.192, 0.196, 0.267);
    vec3 overlay = vec3(0.364, 0.380, 0.502);
    vec3 subtext = vec3(0.561, 0.576, 0.671);

    vec3 col = mix(crust,   mantle,  smoothstep(0.25, 0.45, smoke));
    col = mix(col, surface,  smoothstep(0.40, 0.60, smoke));
    col = mix(col, overlay,  smoothstep(0.56, 0.74, smoke));
    col = mix(col, subtext,  smoothstep(0.68, 0.88, smoke) * 0.55);

    gl_FragColor = vec4(col, 1.0);
}
`,
};

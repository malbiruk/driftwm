//! TOML → config-type conversion helpers.
//!
//! Bridges raw serde structs in `super::toml` to the processed types in
//! `super::types`, applying defaults, clamping, and validation. No
//! compositor state is touched — these are pure functions.

use std::collections::HashMap;

use smithay::utils::Transform;

use super::parse::{parse_key_combo, parse_mouse_binding};
use super::toml::{
    BackendFileConfig, CanvasSizeFile, ClickThroughFile, ConfinePointerFile, DecorationFileConfig,
    EffectsFileConfig, HotCornersFile, LayerRuleFile, OutputOutlineConfig, OutputRuleFile,
    PassListFile, PinnedToScreenFile, RestoreWindowsFile, WidgetFile, WindowRuleFile, ZoomMinFile,
};
use super::types::{
    AppliedLayerRule, BackendConfig, CanvasSize, ConfinePointer, DecorationConfig, DecorationMode,
    EffectsConfig, FocusPlacement, FontWeight, GpuScope, HotCorners, LayerRule, ModKey,
    OutputConfig, OutputMode, OutputOutlineSettings, OutputPosition, PassList, Pattern,
    PinnedToScreen, RenderGpu, RestoreWindows, TitleAlign, WidgetKind, WindowRule, ZoomMin,
};
use crate::canvas::{CanvasBounds, POSITION_LIMIT};

/// How actionable a config warning is. The error bar has room for one message,
/// so `Rejected` (a value the compositor couldn't use) sorts ahead of
/// `Corrected` (a notice on a config that loads and works: a value clamped to
/// something usable, or one kept as written that can never take effect).
/// Declaration order is the sort order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Severity {
    Rejected,
    Corrected,
}

/// Config warnings tagged with severity; sorted by it before display.
pub(super) type Warnings = Vec<(Severity, String)>;

fn push_warn(errors: &mut Warnings, severity: Severity, msg: String) {
    tracing::warn!("{msg}");
    errors.push((severity, msg));
}

/// Warn about a value the compositor could not use (ignored or defaulted) — as
/// opposed to one it auto-clamped; see [`Severity`].
pub(super) fn collect_warn(errors: &mut Warnings, msg: String) {
    push_warn(errors, Severity::Rejected, msg);
}

/// Warn about a value the compositor kept as written but that can never take
/// effect; see [`Severity`].
pub(super) fn corrected_warn(errors: &mut Warnings, msg: String) {
    push_warn(errors, Severity::Corrected, msg);
}

/// Clamp into `[min, max]`, warning when out of range so invalid numeric
/// config is surfaced rather than silently corrected.
pub(super) fn clamp_warn<T>(value: T, min: T, max: T, field: &str, errors: &mut Warnings) -> T
where
    T: PartialOrd + std::fmt::Display + Copy,
{
    use std::cmp::Ordering;
    // `partial_cmp` returns None for NaN; group it with the below-min case so an
    // invalid float is clamped and surfaced instead of passing every comparison.
    if matches!(value.partial_cmp(&min), None | Some(Ordering::Less)) {
        push_warn(
            errors,
            Severity::Corrected,
            format!("config: {field} {value} below minimum {min}, using {min}"),
        );
        min
    } else if value > max {
        push_warn(
            errors,
            Severity::Corrected,
            format!("config: {field} {value} above maximum {max}, using {max}"),
        );
        max
    } else {
        value
    }
}

/// Validate a lerp/scale factor in (0, 1]: reject `<= 0`/NaN back to `default`
/// with a warning (0 would freeze motion), clamp `> 1` down to 1.
pub(super) fn unit_range_or_default(
    value: Option<f64>,
    field: &str,
    default: f64,
    errors: &mut Warnings,
) -> f64 {
    match value {
        Some(v) if v <= 0.0 || v.is_nan() => {
            collect_warn(
                errors,
                format!("config: {field} {v} must be in (0, 1], using {default}"),
            );
            default
        }
        other => clamp_warn(other.unwrap_or(default), 0.0, 1.0, field, errors),
    }
}

/// Validate a value the code goes on to *divide by*: reject `<= 0`/NaN back to
/// `default` with a warning. Flooring at zero would be wrong here — zero isn't a
/// hair trigger, it makes the ratio the value feeds infinite (or NaN at rest),
/// and nothing measured against that ratio can ever win. `inf` passes, as in
/// [`non_negative_or_inf`].
pub(super) fn positive_or_default(
    value: Option<f64>,
    field: &str,
    default: f64,
    errors: &mut Warnings,
) -> f64 {
    match value {
        Some(v) if v <= 0.0 || v.is_nan() => {
            collect_warn(
                errors,
                format!("config: {field} {v} must be positive, using {default}"),
            );
            default
        }
        other => other.unwrap_or(default),
    }
}

/// Reject `inf` and `nan`, which TOML accepts as floats, back to `default` with
/// a warning, ahead of the key's own range check. A floor at zero alone would
/// pass `inf` on, where it sends the camera, the zoom or a window to infinity,
/// and turn `nan` and `-inf` into 0, which means "off" for several keys.
pub(super) fn finite_or_default(
    value: Option<f64>,
    field: &str,
    default: f64,
    errors: &mut Warnings,
) -> f64 {
    match value {
        Some(v) if !v.is_finite() => {
            collect_warn(
                errors,
                format!("config: {field} {v} must be a finite number, using {default}"),
            );
            default
        }
        other => other.unwrap_or(default),
    }
}

/// Floor a value at zero, warning when it was negative (or NaN). For knobs with
/// a natural lower bound but no upper limit (speeds, steps, distances, sizes).
pub(super) fn non_negative<T>(value: T, field: &str, errors: &mut Warnings) -> T
where
    T: PartialOrd + std::fmt::Display + Copy + Default,
{
    let zero = T::default();
    if matches!(
        value.partial_cmp(&zero),
        None | Some(std::cmp::Ordering::Less)
    ) {
        push_warn(
            errors,
            Severity::Corrected,
            format!("config: {field} {value} is negative, using 0"),
        );
        zero
    } else {
        value
    }
}

/// [`finite_or_default`], then [`non_negative`], under one key name. For a key
/// whose `inf` would send the camera, the zoom or a window to infinity.
pub(super) fn finite_non_negative(
    value: Option<f64>,
    field: &str,
    default: f64,
    errors: &mut Warnings,
) -> f64 {
    non_negative(
        finite_or_default(value, field, default, errors),
        field,
        errors,
    )
}

/// [`non_negative`], with `nan` back to `default` and a warning rather than to
/// 0. For a threshold or distance, where `inf` reads as "never" or "always" and
/// passes.
pub(super) fn non_negative_or_inf(
    value: Option<f64>,
    field: &str,
    default: f64,
    errors: &mut Warnings,
) -> f64 {
    match value {
        Some(v) if v.is_nan() => {
            collect_warn(
                errors,
                format!("config: {field} {v} is not a number, using {default}"),
            );
            default
        }
        other => non_negative(other.unwrap_or(default), field, errors),
    }
}

pub(super) fn parse_color(s: &str) -> Option<[u8; 4]> {
    let hex = s.strip_prefix('#')?;
    // The slices below are byte offsets, which a multi-byte character straddles,
    // and `from_str_radix` takes a leading `+` in each pair.
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some([r, g, b, 0xFF])
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some([r, g, b, a])
        }
        _ => None,
    }
}

/// `section` is the table's dotted name, which every warning carries.
pub(super) fn parse_output_outline(
    raw: OutputOutlineConfig,
    section: &str,
    errors: &mut Warnings,
) -> OutputOutlineSettings {
    let defaults = OutputOutlineSettings::default();
    let color = match raw.color {
        Some(s) => parse_color(&s).unwrap_or_else(|| {
            collect_warn(
                errors,
                format!("config: invalid {section} color '{s}', using default"),
            );
            defaults.color
        }),
        None => defaults.color,
    };
    OutputOutlineSettings {
        color,
        thickness: clamp_warn(
            raw.thickness.unwrap_or(defaults.thickness),
            0,
            i32::MAX,
            &format!("{section}.thickness"),
            errors,
        ),
        opacity: clamp_warn(
            raw.opacity.unwrap_or(defaults.opacity),
            0.0,
            1.0,
            &format!("{section}.opacity"),
            errors,
        ),
    }
}

fn resolve_color(
    opt: Option<String>,
    default: [u8; 4],
    name: &str,
    errors: &mut Warnings,
) -> [u8; 4] {
    match opt {
        Some(s) => parse_color(&s).unwrap_or_else(|| {
            collect_warn(
                errors,
                format!("config: invalid {name} color '{s}', using default"),
            );
            default
        }),
        None => default,
    }
}

pub(super) fn parse_decoration_config(
    raw: DecorationFileConfig,
    errors: &mut Warnings,
) -> DecorationConfig {
    let defaults = DecorationConfig::default();

    let default_mode = match raw.default_mode.as_deref() {
        Some("client") | None => DecorationMode::Client,
        Some("minimal") => DecorationMode::Minimal,
        Some("none") => DecorationMode::None,
        Some("server") => {
            // Reserved for per-window rules. As a global default it's a footgun:
            // GTK/Electron toolkits ignore xdg-decoration and keep drawing CSD,
            // producing a double title bar.
            collect_warn(
                errors,
                "config: default_mode = \"server\" is not supported globally (many toolkits \
                 ignore xdg-decoration and draw double titlebars). Use it in [[window_rules]] \
                 for specific apps instead. Falling back to \"client\"."
                    .to_string(),
            );
            DecorationMode::Client
        }
        Some(other) => {
            collect_warn(
                errors,
                format!("config: unknown default_mode '{other}', using client"),
            );
            DecorationMode::Client
        }
    };

    let font_weight = match raw
        .font_weight
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .as_deref()
    {
        Some("thin" | "hairline") => FontWeight::Thin,
        Some("extralight" | "extra-light" | "ultralight") => FontWeight::ExtraLight,
        Some("light") => FontWeight::Light,
        Some("normal" | "regular") => FontWeight::Normal,
        Some("medium") | None => FontWeight::Medium,
        Some("semibold" | "semi-bold" | "demibold") => FontWeight::SemiBold,
        Some("bold") => FontWeight::Bold,
        Some("extrabold" | "extra-bold" | "ultrabold") => FontWeight::ExtraBold,
        Some("black" | "heavy") => FontWeight::Black,
        Some(other) => {
            collect_warn(
                errors,
                format!("config: unknown font_weight '{other}', using medium"),
            );
            FontWeight::Medium
        }
    };

    let title_align = match raw.title_align.as_deref() {
        Some("left") => TitleAlign::Left,
        Some("center") | None => TitleAlign::Center,
        Some(other) => {
            collect_warn(
                errors,
                format!("config: unknown title_align '{other}', using center"),
            );
            TitleAlign::Center
        }
    };

    DecorationConfig {
        bg_color: resolve_color(raw.bg_color, defaults.bg_color, "bg_color", errors),
        fg_color: resolve_color(raw.fg_color, defaults.fg_color, "fg_color", errors),
        corner_radius: clamp_warn(
            raw.corner_radius.unwrap_or(defaults.corner_radius),
            0,
            MAX_DECORATION_PX,
            "decorations.corner_radius",
            errors,
        ),
        default_mode,
        border_width: clamp_warn(
            raw.border_width.unwrap_or(defaults.border_width),
            0,
            MAX_DECORATION_PX,
            "decorations.border_width",
            errors,
        ),
        border_color: resolve_color(
            raw.border_color,
            defaults.border_color,
            "border_color",
            errors,
        ),
        border_color_focused: resolve_color(
            raw.border_color_focused,
            defaults.border_color_focused,
            "border_color_focused",
            errors,
        ),
        opacity: clamp_warn(
            raw.opacity.unwrap_or(defaults.opacity),
            0.0,
            1.0,
            "decorations.opacity",
            errors,
        ),
        opacity_focused: clamp_warn(
            raw.opacity_focused.unwrap_or(defaults.opacity_focused),
            0.0,
            1.0,
            "decorations.opacity_focused",
            errors,
        ),
        blur: raw.blur.unwrap_or(defaults.blur),
        shadow: raw.shadow.unwrap_or(defaults.shadow),
        title_bar_height: clamp_warn(
            raw.title_bar_height.unwrap_or(defaults.title_bar_height),
            1,
            MAX_DECORATION_PX,
            "decorations.title_bar_height",
            errors,
        ),
        font: raw.font.unwrap_or(defaults.font),
        font_size: clamp_warn(
            raw.font_size.unwrap_or(defaults.font_size),
            1,
            u32::MAX,
            "decorations.font_size",
            errors,
        ),
        font_weight,
        title_align,
    }
}

pub(super) fn parse_pattern(s: String, errors: &mut Warnings) -> Pattern {
    // Strings wrapped in `/…/` are treated as regular expressions.
    // Everything else is a glob pattern (`*` = any sequence of chars).
    if s.len() >= 2 && s.starts_with('/') && s.ends_with('/') {
        let inner = &s[1..s.len() - 1];
        match regex::Regex::new(inner) {
            Ok(re) => return Pattern::Regex(re),
            Err(e) => collect_warn(
                errors,
                format!("config: invalid regex '/{inner}/': {e}, treating as literal glob"),
            ),
        }
    }
    Pattern::Glob(s)
}

/// Parse a `pass_keys` / `pass_mouse` value: a list keeps the combos `parse`
/// accepts, and one left with none is not set, as only `false` empties what
/// earlier rules listed. `field` names the key in the warning, `kind` the combo
/// it wanted ("key", "mouse").
fn parse_pass_list<C>(
    value: Option<PassListFile>,
    field: &str,
    kind: &str,
    errors: &mut Warnings,
    parse: impl Fn(&str) -> Result<C, String>,
) -> Option<PassList<C>> {
    match value? {
        PassListFile::Bool(false) => Some(PassList::None),
        PassListFile::Bool(true) => Some(PassList::All),
        PassListFile::List(strs) => {
            let combos: Vec<C> = strs
                .iter()
                .filter_map(|s| match parse(s) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        collect_warn(
                            errors,
                            format!("config: {field} invalid {kind} combo '{s}': {e}"),
                        );
                        None
                    }
                })
                .collect();
            (!combos.is_empty()).then_some(PassList::Only(combos))
        }
    }
}

fn parse_rule_position([x, y]: [i64; 2], field: &str, errors: &mut Warnings) -> Option<(i64, i64)> {
    let range = -POSITION_LIMIT..=POSITION_LIMIT;
    if range.contains(&x) && range.contains(&y) {
        Some((x, y))
    } else {
        collect_warn(
            errors,
            format!("config: {field} must be within ±{POSITION_LIMIT}, got [{x}, {y}]"),
        );
        None
    }
}

fn parse_rule_color(color: &str, field: &str, errors: &mut Warnings) -> Option<[u8; 4]> {
    let parsed = parse_color(color);
    if parsed.is_none() {
        collect_warn(
            errors,
            format!("config: {field} '{color}' invalid, ignoring"),
        );
    }
    parsed
}

pub(super) fn parse_window_rule(
    rule: WindowRuleFile,
    mod_key: ModKey,
    errors: &mut Warnings,
) -> Option<WindowRule> {
    let WindowRuleFile {
        app_id,
        title,
        position,
        size,
        fullscreen,
        focus_on_open,
        focus_on_request,
        snap,
        resize_on_border,
        widget,
        pinned_to_screen,
        suspend_on_close,
        restore_windows,
        preserve_aspect_ratio,
        decoration,
        blur,
        opacity,
        confine_pointer,
        scroll_factor,
        pass_keys,
        pass_mouse,
        border_width,
        border_color,
        border_color_focused,
        corner_radius,
        shadow,
        capture,
        output,
        layer_order,
    } = rule;
    if app_id.is_none() && title.is_none() {
        collect_warn(
            errors,
            "config: window rule has no match criteria (app_id/title), skipping".to_string(),
        );
        return None;
    }
    if layer_order.is_some() {
        collect_warn(
            errors,
            "config: window rule layer_order moved to [[layer_rules]]".to_string(),
        );
    }
    // None = "field not set" → window inherits [decorations] default_mode.
    // Some(_) = explicit user choice that overrides the default.
    let decoration = match decoration.as_deref() {
        None => None,
        Some("none") => Some(DecorationMode::None),
        Some("minimal") => Some(DecorationMode::Minimal),
        Some("server") => Some(DecorationMode::Server),
        Some("client") => Some(DecorationMode::Client),
        Some(other) => {
            collect_warn(
                errors,
                format!("config: unknown decoration mode '{other}', ignoring it"),
            );
            None
        }
    };
    let widget = match widget {
        None => None,
        Some(WidgetFile::Bool(false)) => Some(WidgetKind::Off),
        Some(WidgetFile::Bool(true)) => Some(WidgetKind::Fixed),
        Some(WidgetFile::Name(name)) => match name.as_str() {
            "movable" => Some(WidgetKind::Movable),
            other => {
                collect_warn(
                    errors,
                    format!("config: unknown widget '{other}', ignoring it"),
                );
                None
            }
        },
    };
    let pinned_to_screen = match pinned_to_screen {
        None => None,
        Some(PinnedToScreenFile::Bool(false)) => Some(PinnedToScreen::Off),
        Some(PinnedToScreenFile::Bool(true)) => Some(PinnedToScreen::Middle),
        Some(PinnedToScreenFile::Name(name)) => match name.parse() {
            Ok(edge) => Some(PinnedToScreen::Edge(edge)),
            Err(_) => {
                collect_warn(
                    errors,
                    format!("config: unknown pinned_to_screen '{name}', ignoring it"),
                );
                None
            }
        },
    };
    let confine_pointer = match confine_pointer {
        None => None,
        Some(ConfinePointerFile::Bool(false)) => Some(ConfinePointer::Off),
        Some(ConfinePointerFile::Bool(true)) => Some(ConfinePointer::Always),
        Some(ConfinePointerFile::Name(name)) => match name.as_str() {
            "fullscreen" => Some(ConfinePointer::Fullscreen),
            other => {
                collect_warn(
                    errors,
                    format!("config: unknown confine_pointer '{other}', ignoring it"),
                );
                None
            }
        },
    };
    let restore_windows = restore_windows.and_then(|raw| match parse_restore_windows(raw) {
        Ok(mode) => Some(mode),
        Err(other) => {
            collect_warn(
                errors,
                format!("config: unknown restore_windows '{other}' in a window rule, ignoring it"),
            );
            None
        }
    });
    let pass_keys = parse_pass_list(pass_keys, "pass_keys", "key", errors, |s| {
        parse_key_combo(s, mod_key).map(|mut c| {
            c.normalize();
            c
        })
    });
    let pass_mouse = parse_pass_list(pass_mouse, "pass_mouse", "mouse", errors, |s| {
        parse_mouse_binding(s, mod_key)
    });
    let app_id = app_id.map(|s| parse_pattern(s, errors));
    let title = title.map(|s| parse_pattern(s, errors));
    let position = position.and_then(|p| parse_rule_position(p, "window rule position", errors));
    let size = size.and_then(|[w, h]| {
        if w > 0 && h > 0 {
            Some((w, h))
        } else {
            collect_warn(
                errors,
                format!("config: window rule size must be positive, got [{w}, {h}]"),
            );
            None
        }
    });
    let opacity = opacity.map(|v| clamp_warn(v, 0.0, 1.0, "window rule opacity", errors));
    // An app is told 1/256 px, so less would lose slow scrolls, and a huge one
    // would overflow the wheel steps, which are whole numbers.
    let scroll_factor =
        scroll_factor.map(|v| clamp_warn(v, 0.1, 100.0, "window rule scroll_factor", errors));
    let border_width = border_width
        .map(|bw| clamp_warn(bw, 0, MAX_DECORATION_PX, "window rule border_width", errors));
    let corner_radius = corner_radius.map(|cr| {
        clamp_warn(
            cr,
            0,
            MAX_DECORATION_PX,
            "window rule corner_radius",
            errors,
        )
    });
    let border_color =
        border_color.and_then(|s| parse_rule_color(&s, "window rule border_color", errors));
    let border_color_focused = border_color_focused
        .and_then(|s| parse_rule_color(&s, "window rule border_color_focused", errors));
    Some(WindowRule {
        app_id,
        title,
        position,
        size,
        fullscreen,
        focus_on_open,
        focus_on_request,
        snap,
        resize_on_border,
        widget,
        pinned_to_screen,
        suspend_on_close,
        restore_windows,
        preserve_aspect_ratio,
        decoration,
        blur,
        opacity,
        confine_pointer,
        scroll_factor,
        pass_keys,
        pass_mouse,
        border_width,
        border_color,
        border_color_focused,
        corner_radius,
        shadow,
        capture,
        output,
    })
}

pub(super) fn parse_layer_rule(rule: LayerRuleFile, errors: &mut Warnings) -> LayerRule {
    let LayerRuleFile {
        namespace,
        position,
        layer_order,
        opacity,
        blur,
        border_width,
        border_color,
        corner_radius,
        shadow,
        capture,
        click_through,
    } = rule;
    let click_through = click_through.and_then(|value| match value {
        ClickThroughFile::Bool(false) => Some(false),
        ClickThroughFile::Name(name) if name == "transparent" => Some(true),
        _ => {
            collect_warn(
                errors,
                "config: layer rule click_through takes false or \"transparent\", ignoring it"
                    .to_string(),
            );
            None
        }
    });
    LayerRule {
        namespace: parse_pattern(namespace, errors),
        position: position.and_then(|p| parse_rule_position(p, "layer rule position", errors)),
        applied: AppliedLayerRule {
            layer_order,
            opacity: opacity.map(|v| clamp_warn(v, 0.0, 1.0, "layer rule opacity", errors)),
            blur,
            border_width: border_width
                .map(|bw| clamp_warn(bw, 0, MAX_DECORATION_PX, "layer rule border_width", errors)),
            border_color: border_color
                .and_then(|s| parse_rule_color(&s, "layer rule border_color", errors)),
            corner_radius: corner_radius
                .map(|cr| clamp_warn(cr, 0, MAX_DECORATION_PX, "layer rule corner_radius", errors)),
            shadow,
            capture,
            click_through,
        },
    }
}

/// The floor a `zoom.min` value names, or the unknown name back for the caller
/// to warn about.
pub(super) fn parse_zoom_min(raw: ZoomMinFile) -> Result<ZoomMin, String> {
    match raw {
        ZoomMinFile::Number(n) => Ok(ZoomMin::Fixed(n)),
        ZoomMinFile::Name(name) if name == "fit" => Ok(ZoomMin::Fit),
        ZoomMinFile::Name(name) => Err(name),
    }
}

/// The extent a `canvas.size` value gives. A value the canvas cannot take
/// warns and leaves it infinite; a fraction or one past the position limit is
/// corrected with a notice.
pub(super) fn parse_canvas_size(raw: Option<CanvasSizeFile>, errors: &mut Warnings) -> CanvasSize {
    match raw {
        None => CanvasSize::Infinite,
        Some(CanvasSizeFile::Name(name)) => match name.as_str() {
            "infinite" => CanvasSize::Infinite,
            "windows" => CanvasSize::Windows,
            other => {
                collect_warn(
                    errors,
                    format!("config: unknown canvas.size '{other}', using \"infinite\""),
                );
                CanvasSize::Infinite
            }
        },
        Some(CanvasSizeFile::Fixed(dims)) => {
            if let Some(bad) = dims.into_iter().find(|v| !v.is_finite() || *v < 1.0) {
                collect_warn(
                    errors,
                    format!(
                        "config: canvas.size {bad} must be a finite number of at least 1, \
                         using \"infinite\""
                    ),
                );
                return CanvasSize::Infinite;
            }
            let [w, h] = dims.map(|v| {
                let v = clamp_warn(v, 1.0, POSITION_LIMIT as f64, "canvas.size", errors);
                let whole = v.round();
                if whole != v {
                    corrected_warn(
                        errors,
                        format!("config: canvas.size {v} is not a whole number, using {whole}"),
                    );
                }
                whole
            });
            CanvasSize::Fixed(CanvasBounds::fixed(w, h))
        }
    }
}

/// The mode a `restore_windows` value names, or the unknown name back for the
/// caller to warn about.
pub(super) fn parse_restore_windows(raw: RestoreWindowsFile) -> Result<RestoreWindows, String> {
    match raw {
        RestoreWindowsFile::Bool(false) => Ok(RestoreWindows::Off),
        RestoreWindowsFile::Bool(true) => Ok(RestoreWindows::StandIn),
        RestoreWindowsFile::Name(name) if name == "relaunch" => Ok(RestoreWindows::Relaunch),
        RestoreWindowsFile::Name(name) => Err(name),
    }
}

pub(super) fn parse_effects_config(raw: EffectsFileConfig, errors: &mut Warnings) -> EffectsConfig {
    if raw.animate_blur.is_some() {
        collect_warn(
            errors,
            "config: [effects] animate_blur is deprecated — animated blur is throttled by \
             animate_blur_fps now (default 20, 0 = off)"
                .to_string(),
        );
    }
    EffectsConfig {
        blur_radius: raw.blur_radius.unwrap_or(5),
        blur_strength: finite_non_negative(raw.blur_strength, "effects.blur_strength", 1.5, errors),
        // 0 = off (frost freezes, stops re-sampling the animated wallpaper).
        animate_blur_fps: raw.animate_blur_fps.unwrap_or(20).min(144),
        animation_speed: unit_range_or_default(
            raw.animation_speed,
            "effects.animation_speed",
            0.5,
            errors,
        ),
        animation_scale: unit_range_or_default(
            raw.animation_scale,
            "effects.animation_scale",
            0.95,
            errors,
        ),
    }
}

pub(super) fn parse_backend_config(raw: BackendFileConfig, errors: &mut Warnings) -> BackendConfig {
    let render_gpu = match raw.render_gpu.as_deref().map(str::trim) {
        None | Some("auto") | Some("") => RenderGpu::Auto,
        Some("integrated") => RenderGpu::Integrated,
        Some("discrete") => RenderGpu::Discrete,
        Some(path) if path.starts_with('/') => RenderGpu::Path(path.to_string()),
        Some(other) => {
            collect_warn(
                errors,
                format!(
                    "config: [backend] render_gpu \"{other}\" is not auto, integrated, \
                     discrete or an absolute /dev/dri/cardN path, using auto"
                ),
            );
            RenderGpu::Auto
        }
    };
    let gpus = match raw.gpus.as_deref().map(str::trim) {
        None | Some("all") | Some("") => GpuScope::All,
        Some("render") => GpuScope::RenderOnly,
        Some(other) => {
            collect_warn(
                errors,
                format!("config: [backend] gpus \"{other}\" is not all or render, using all"),
            );
            GpuScope::All
        }
    };
    BackendConfig {
        render_gpu,
        gpus,
        wait_for_frame_completion: raw.wait_for_frame_completion.unwrap_or(false),
        disable_direct_scanout: raw.disable_direct_scanout.unwrap_or(false),
        disable_explicit_sync: raw.disable_explicit_sync.unwrap_or(false),
        disable_hardware_cursor: raw.disable_hardware_cursor.unwrap_or(false),
        max_capture_fps: raw.max_capture_fps.unwrap_or(0),
    }
}

pub(super) fn parse_transform(s: &str) -> Result<Transform, String> {
    match s {
        "normal" => Ok(Transform::Normal),
        "90" => Ok(Transform::_90),
        "180" => Ok(Transform::_180),
        "270" => Ok(Transform::_270),
        "flipped" => Ok(Transform::Flipped),
        "flipped-90" => Ok(Transform::Flipped90),
        "flipped-180" => Ok(Transform::Flipped180),
        "flipped-270" => Ok(Transform::Flipped270),
        _ => Err(format!("unknown transform '{s}'")),
    }
}

/// Ceiling for a border width or corner radius, in pixels. Both are summed with
/// the shadow pad and with other window edges in `i32` (see `render/chrome.rs`),
/// so the old `i32::MAX` ceiling overflowed there — a panic in a debug build, a
/// wrapped negative pad in release. Well past any real panel, and small enough
/// that every such sum stays inside `i32`.
pub(super) const MAX_DECORATION_PX: i32 = 4096;

pub(super) fn parse_output_mode(s: &str) -> Result<OutputMode, String> {
    if s == "preferred" {
        return Ok(OutputMode::Preferred);
    }
    if s == "max" {
        return Ok(OutputMode::Max);
    }
    // "WxH" or "WxH@Hz"
    let (res_part, hz_part) = match s.split_once('@') {
        Some((res, hz)) => (res, Some(hz)),
        None => (s, None),
    };
    let (w_str, h_str) = res_part
        .split_once('x')
        .ok_or_else(|| format!("invalid mode '{s}', expected WxH or WxH@Hz"))?;
    let w: i32 = w_str
        .parse()
        .map_err(|_| format!("invalid width in mode '{s}'"))?;
    let h: i32 = h_str
        .parse()
        .map_err(|_| format!("invalid height in mode '{s}'"))?;
    match hz_part {
        Some(hz_str) => {
            let hz: u32 = hz_str
                .parse()
                .map_err(|_| format!("invalid refresh rate in mode '{s}'"))?;
            Ok(OutputMode::SizeRefresh(w, h, hz))
        }
        None => Ok(OutputMode::Size(w, h)),
    }
}

pub(super) fn parse_output_position(val: &::toml::Value) -> Result<OutputPosition, String> {
    match val {
        ::toml::Value::String(s) if s == "auto" => Ok(OutputPosition::Auto),
        ::toml::Value::String(s) => Err(format!(
            "invalid position '{s}', expected \"auto\" or [x, y]"
        )),
        ::toml::Value::Array(arr) => {
            if arr.len() != 2 {
                return Err(format!(
                    "position array must have 2 elements, got {}",
                    arr.len()
                ));
            }
            let x = arr[0]
                .as_integer()
                .ok_or("position[0] must be an integer")? as i32;
            let y = arr[1]
                .as_integer()
                .ok_or("position[1] must be an integer")? as i32;
            Ok(OutputPosition::Fixed(x, y))
        }
        _ => Err("position must be \"auto\" or [x, y]".into()),
    }
}

/// One of the nine `focus_placement` values, case- and whitespace-insensitive.
/// `None` for anything else, so both call sites can warn in their own house
/// style rather than share a message.
pub(super) fn parse_focus_placement(s: &str) -> Option<FocusPlacement> {
    Some(match s.trim().to_lowercase().as_str() {
        "center" => FocusPlacement::Center,
        "top" => FocusPlacement::Top,
        "bottom" => FocusPlacement::Bottom,
        "left" => FocusPlacement::Left,
        "right" => FocusPlacement::Right,
        "top-left" => FocusPlacement::TopLeft,
        "top-right" => FocusPlacement::TopRight,
        "bottom-left" => FocusPlacement::BottomLeft,
        "bottom-right" => FocusPlacement::BottomRight,
        _ => return None,
    })
}

pub(super) fn parse_output_rule(
    r: OutputRuleFile,
    errors: &mut Warnings,
) -> Result<OutputConfig, String> {
    let scale = match r.scale {
        Some(s) if !(s.is_finite() && s > 0.0) => {
            return Err(format!(
                "scale {s} for '{}' must be positive and finite",
                r.name
            ));
        }
        other => other,
    };
    let transform = r.transform.map(|s| parse_transform(&s)).transpose()?;
    let mut position = r
        .position
        .map(|v| parse_output_position(&v))
        .transpose()?
        .unwrap_or_default();
    // A fixed position would put every wildcard-matched monitor at the same
    // spot, so it's meaningless — drop it but keep the rest of the entry.
    if r.name == "*" && matches!(position, OutputPosition::Fixed(..)) {
        collect_warn(
            errors,
            "config: [[outputs]] wildcard \"*\" can't have a fixed position, using \"auto\""
                .to_string(),
        );
        position = OutputPosition::Auto;
    }
    let mode = r
        .mode
        .map(|s| parse_output_mode(&s))
        .transpose()?
        .unwrap_or_default();

    let hot_corners = match r.hot_corners {
        Some(hcf) => parse_hot_corners(hcf, errors)?,
        None => HotCorners::default(),
    };

    // Warn-and-inherit rather than `?`: an `Err` here would make the caller drop
    // the whole entry, so one typo would silently take this monitor's scale,
    // mode, transform and hot corners with it. Staying `None` also keeps
    // "inherit the global" distinct from an explicit `"center"`.
    let focus_placement = r.focus_placement.as_deref().and_then(|s| {
        let parsed = parse_focus_placement(s);
        if parsed.is_none() {
            collect_warn(
                errors,
                format!(
                    "config: unknown [[outputs]] focus_placement '{s}' for '{}', \
                     using the top-level value",
                    r.name
                ),
            );
        }
        parsed
    });

    // Warn-and-inherit too, not the clamp to 0 `[snap] outer_gap` takes: an
    // entry has the `[snap]` value to fall back on.
    let outer_gap = r.outer_gap.filter(|&gap| {
        let valid = gap.is_finite() && gap >= 0.0;
        if !valid {
            collect_warn(
                errors,
                format!(
                    "config: [[outputs]] outer_gap {gap} for '{}' must be a finite \
                     number, 0 or more, using [snap] outer_gap",
                    r.name
                ),
            );
        }
        valid
    });

    Ok(OutputConfig {
        name: r.name,
        scale,
        transform,
        position,
        mode,
        hot_corners,
        focus_placement,
        outer_gap,
    })
}

pub(super) fn parse_hot_corners(
    hcf: HotCornersFile,
    errors: &mut Warnings,
) -> Result<HotCorners, String> {
    use super::parse::parse_action;
    use super::types::HotCorner;

    let threshold = hcf.threshold.unwrap_or(HotCorners::DEFAULT_THRESHOLD);
    if !threshold.is_finite() || threshold <= 0.0 {
        return Err(format!(
            "hot_corners.threshold must be a finite positive number, got {threshold}"
        ));
    }

    let mut bindings = HashMap::new();
    for (corner, field, raw) in [
        (HotCorner::TopLeft, "top_left", &hcf.top_left),
        (HotCorner::TopRight, "top_right", &hcf.top_right),
        (HotCorner::BottomLeft, "bottom_left", &hcf.bottom_left),
        (HotCorner::BottomRight, "bottom_right", &hcf.bottom_right),
    ] {
        let Some(s) = raw else { continue };
        if s == "none" {
            bindings.remove(&corner);
            continue;
        }
        match parse_action(s) {
            Ok(action) => {
                bindings.insert(corner, action);
            }
            // Drop only the corner — failing the whole entry would also drop
            // the monitor's scale/mode/position, bringing the display up wrong.
            Err(e) => collect_warn(
                errors,
                format!("config: [outputs.hot_corners] {field} = \"{s}\": {e}"),
            ),
        }
    }

    let disable_when_fullscreen = hcf.disable_when_fullscreen.unwrap_or(true);
    let disable_while_dragging = hcf.disable_while_dragging.unwrap_or(true);

    Ok(HotCorners {
        bindings,
        threshold,
        disable_when_fullscreen,
        disable_while_dragging,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `border_width` was summed with the shadow pad in `i32` in
    /// `render/chrome.rs`, so its old `i32::MAX` ceiling overflowed there.
    #[test]
    fn decoration_sizes_have_a_ceiling() {
        let (config, warnings) = crate::config::Config::from_toml_collect(
            "[decorations]\nborder_width = 2147483647\ncorner_radius = 2147483647\n             title_bar_height = 2147483647\n             [[window_rules]]\napp_id = \"a\"\nborder_width = 2147483647\ncorner_radius = 2147483647\n             [[layer_rules]]\nnamespace = \"b\"\nborder_width = 2147483647\ncorner_radius = 2147483647\n",
        )
        .unwrap();
        assert_eq!(config.decorations.border_width, MAX_DECORATION_PX);
        assert_eq!(config.decorations.corner_radius, MAX_DECORATION_PX);
        assert_eq!(config.decorations.title_bar_height, MAX_DECORATION_PX);
        let rule = &config.window_rules[0];
        assert_eq!(rule.border_width, Some(MAX_DECORATION_PX));
        assert_eq!(rule.corner_radius, Some(MAX_DECORATION_PX));
        let layer = &config.layer_rules[0].applied;
        assert_eq!(layer.border_width, Some(MAX_DECORATION_PX));
        assert_eq!(layer.corner_radius, Some(MAX_DECORATION_PX));
        assert_eq!(warnings.len(), 7, "{warnings:?}");
    }

    #[test]
    fn clamp_warn_in_range_is_silent() {
        let mut errors = Vec::new();
        assert_eq!(clamp_warn(5, 0, 10, "x", &mut errors), 5);
        assert!(errors.is_empty());
    }

    #[test]
    fn clamp_warn_below_min_clamps_and_collects() {
        let mut errors = Vec::new();
        assert_eq!(clamp_warn(-3, 0, 10, "x", &mut errors), 0);
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn clamp_warn_above_max_clamps_and_collects() {
        let mut errors = Vec::new();
        assert_eq!(clamp_warn(99.0, 0.0, 1.0, "x", &mut errors), 1.0);
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn non_negative_passes_through_when_positive() {
        let mut errors = Vec::new();
        assert_eq!(non_negative(3.5, "x", &mut errors), 3.5);
        assert_eq!(non_negative(0, "y", &mut errors), 0);
        assert!(errors.is_empty());
    }

    #[test]
    fn non_negative_floors_and_collects_when_negative() {
        let mut errors = Vec::new();
        assert_eq!(non_negative(-2.0, "x", &mut errors), 0.0);
        assert_eq!(non_negative(-7, "y", &mut errors), 0);
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn nan_is_treated_as_invalid_not_silently_passed() {
        let mut errors = Vec::new();
        assert_eq!(clamp_warn(f64::NAN, 0.0, 1.0, "x", &mut errors), 0.0);
        assert_eq!(non_negative(f64::NAN, "y", &mut errors), 0.0);
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn finite_or_default_rejects_infinity_and_nan_to_the_default() {
        let mut errors = Vec::new();
        for v in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert_eq!(finite_or_default(Some(v), "x", 2.0, &mut errors), 2.0);
        }
        assert_eq!(errors.len(), 3);
    }

    #[test]
    fn finite_or_default_leaves_finite_values_to_the_range_check() {
        let mut errors = Vec::new();
        assert_eq!(finite_or_default(Some(-3.0), "x", 2.0, &mut errors), -3.0);
        assert_eq!(finite_or_default(Some(0.0), "x", 2.0, &mut errors), 0.0);
        assert_eq!(finite_or_default(None, "x", 2.0, &mut errors), 2.0);
        assert!(errors.is_empty());
    }

    #[test]
    fn parse_color_rejects_non_ascii_rather_than_slicing_inside_a_character() {
        // Six, six and eight bytes after the '#': each reaches a branch whose
        // byte slices would land inside a multi-byte character.
        for s in ["#a\u{441}\u{441}0", "#1€23", "#a€bbbb"] {
            assert_eq!(parse_color(s), None, "input: {s}");
        }
        assert_eq!(parse_color("#aabbcc"), Some([0xaa, 0xbb, 0xcc, 0xff]));
    }

    #[test]
    fn parse_color_rejects_a_sign_inside_a_pair() {
        for s in ["#+f+f+f", "#-f-f-f", "#+f+f+f+f", "#-0-0-0-0"] {
            assert_eq!(parse_color(s), None, "input: {s}");
        }
    }

    #[test]
    fn parse_color_accepts_six_and_eight_hex_digits_in_either_case() {
        let cases = [
            ("#000000", [0x00, 0x00, 0x00, 0xff]),
            ("#ffffff", [0xff, 0xff, 0xff, 0xff]),
            ("#AaBbCc", [0xaa, 0xbb, 0xcc, 0xff]),
            ("#12345678", [0x12, 0x34, 0x56, 0x78]),
            ("#DEADbeef", [0xde, 0xad, 0xbe, 0xef]),
        ];
        for (s, rgba) in cases {
            assert_eq!(parse_color(s), Some(rgba), "input: {s}");
        }
    }

    #[test]
    fn parse_transform_all_variants() {
        let cases = [
            ("normal", Transform::Normal),
            ("90", Transform::_90),
            ("180", Transform::_180),
            ("270", Transform::_270),
            ("flipped", Transform::Flipped),
            ("flipped-90", Transform::Flipped90),
            ("flipped-180", Transform::Flipped180),
            ("flipped-270", Transform::Flipped270),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_transform(input).unwrap(), expected, "input: {input}");
        }
    }

    #[test]
    fn parse_transform_invalid() {
        assert!(parse_transform("upside-down").is_err());
        assert!(parse_transform("").is_err());
    }

    #[test]
    fn parse_focus_placement_all_variants() {
        let cases = [
            ("center", FocusPlacement::Center),
            ("top", FocusPlacement::Top),
            ("bottom", FocusPlacement::Bottom),
            ("left", FocusPlacement::Left),
            ("right", FocusPlacement::Right),
            ("top-left", FocusPlacement::TopLeft),
            ("top-right", FocusPlacement::TopRight),
            ("bottom-left", FocusPlacement::BottomLeft),
            ("bottom-right", FocusPlacement::BottomRight),
        ];
        for (input, expected) in cases {
            assert_eq!(
                parse_focus_placement(input),
                Some(expected),
                "input: {input}"
            );
        }
    }

    #[test]
    fn parse_focus_placement_case_and_whitespace_insensitive() {
        let cases = [
            ("  CENTER ", FocusPlacement::Center),
            (" Top", FocusPlacement::Top),
            ("BOTTOM  ", FocusPlacement::Bottom),
            ("\tLeft", FocusPlacement::Left),
            ("RiGhT ", FocusPlacement::Right),
            ("  TOP-Left ", FocusPlacement::TopLeft),
            (" Top-Right ", FocusPlacement::TopRight),
            (" Bottom-LEFT", FocusPlacement::BottomLeft),
            ("  BOTTOM-right  ", FocusPlacement::BottomRight),
        ];
        for (input, expected) in cases {
            assert_eq!(
                parse_focus_placement(input),
                Some(expected),
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn parse_focus_placement_unknown_returns_none() {
        assert_eq!(parse_focus_placement("diagonal"), None);
        assert_eq!(parse_focus_placement(""), None);
    }

    #[test]
    fn parse_mode_preferred() {
        assert_eq!(
            parse_output_mode("preferred").unwrap(),
            OutputMode::Preferred
        );
    }

    #[test]
    fn parse_mode_max() {
        assert_eq!(parse_output_mode("max").unwrap(), OutputMode::Max);
    }

    #[test]
    fn parse_mode_size() {
        assert_eq!(
            parse_output_mode("1920x1080").unwrap(),
            OutputMode::Size(1920, 1080)
        );
    }

    #[test]
    fn parse_mode_size_refresh() {
        assert_eq!(
            parse_output_mode("2560x1440@144").unwrap(),
            OutputMode::SizeRefresh(2560, 1440, 144)
        );
    }

    #[test]
    fn parse_mode_invalid() {
        assert!(parse_output_mode("big").is_err());
        assert!(parse_output_mode("1920").is_err());
        assert!(parse_output_mode("1920x1080@fast").is_err());
    }

    #[test]
    fn parse_position_auto() {
        let val = ::toml::Value::String("auto".into());
        assert_eq!(parse_output_position(&val).unwrap(), OutputPosition::Auto);
    }

    #[test]
    fn parse_position_fixed() {
        let val = ::toml::Value::Array(vec![
            ::toml::Value::Integer(100),
            ::toml::Value::Integer(-200),
        ]);
        assert_eq!(
            parse_output_position(&val).unwrap(),
            OutputPosition::Fixed(100, -200)
        );
    }

    #[test]
    fn parse_position_invalid_string() {
        let val = ::toml::Value::String("left".into());
        assert!(parse_output_position(&val).is_err());
    }

    #[test]
    fn parse_position_wrong_array_length() {
        let val = ::toml::Value::Array(vec![::toml::Value::Integer(1)]);
        assert!(parse_output_position(&val).is_err());
    }
}

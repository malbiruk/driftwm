//! The keys, buttons and gestures the pages name in their prose, against the
//! default bindings. The walk reads `README.md` and `docs/*.md` outside fences
//! and generated blocks for three forms of combo: a span of modifiers, then ` + `
//! and a trigger (`Mod+Ctrl` + drag); a whole combo in one span (`Mod+F`); and a
//! range (`Mod+1` to `Mod+4`, `Ctrl+Alt+F1` to `F12`). It reads each mention with
//! Super as Mod into the bindings it names, and a mention is known when one row
//! holds every one of them, however the page spells it. A lowercase `mod+x` is
//! a config example, and a span with one bare key (`Enter`, `F12`) is no combo.
//!
//! It reads gestures told in words too ("pinch in with 4 fingers", "rest 4
//! fingers") through the config's own trigger parsers; device and starting
//! context are inferred from the words around them (`dev/docs/testing.md`).
//! Every count of fingers outside code and links must be in such a gesture, in a
//! combo, in a pin's phrase or in `NOT_BINDINGS`.
//!
//! A pin holds a phrase of a page instead: a bare key that is a binding
//! (`Print`), a sentence the walk cannot read, a sentence about `Alt` as Mod, or
//! one that no key or button runs an action. The walk requires a pin in one place
//! only: where a span of modifiers and ` + ` come before words that name no
//! trigger, a pin's phrase must start at that span.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Range, RangeInclusive};
use std::sync::LazyLock;

use driftwm::config::{
    ACTION_NAMES, BindingContext, Config, GestureBinding, GestureTrigger, KeyCombo, ModKey,
    MouseBinding, parse_gesture_binding, parse_key_combo, parse_mouse_binding, parse_touch_trigger,
};
use regex::{Captures, Regex};

mod docs_common;
use docs_common::{
    Heading, Table, collapsed, fences, generated_blocks, headings, inline_spans, read,
    readme_and_docs, repo, tables,
};

use BindingContext::{Anywhere, OnCanvas, OnWindow};
use Device::{Touchscreen, Trackpad};
use ModKey::{Alt, Super};
use Reads::{Gesture, Key, Mouse, NoButton, NoKey, Walk, Words};

/// How a row becomes bindings.
enum Reads {
    /// The label is a combo as the pages write it, read as the walk reads one.
    Walk,
    /// The label is a gesture in words on this device, read as the walk reads
    /// one.
    Words(Device),
    /// A pin: the label is a phrase of a page, and this the binding it tells
    /// of, as the config spells it.
    Key(&'static str),
    Mouse(&'static str),
    Gesture(&'static str),
    /// A pin on a sentence that no key runs the action.
    NoKey,
    /// A pin on a sentence that no mouse button runs the action.
    NoButton,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Device {
    Trackpad,
    Touchscreen,
}

struct Row {
    label: &'static str,
    reads: Reads,
    context: BindingContext,
    mod_key: ModKey,
    /// The config's spelling. `<dir>` stands for the direction of each arrow,
    /// `<n>` for each number of a range, `none` for no binding.
    action: &'static str,
}

fn row(
    label: &'static str,
    reads: Reads,
    context: BindingContext,
    mod_key: ModKey,
    action: &'static str,
) -> Row {
    Row {
        label,
        reads,
        context,
        mod_key,
        action,
    }
}

/// The walk reads with Super as Mod, so its rows do too.
fn walk(label: &'static str, context: BindingContext, action: &'static str) -> Row {
    row(label, Walk, context, Super, action)
}

fn trackpad(label: &'static str, context: BindingContext, action: &'static str) -> Row {
    row(label, Words(Trackpad), context, Super, action)
}

fn touchscreen(label: &'static str, context: BindingContext, action: &'static str) -> Row {
    row(label, Words(Touchscreen), context, Super, action)
}

/// What the pages tell of the default bindings with `mod_key` as Mod; when the
/// defaults disagree, correct the page, then the row.
fn rows() -> Vec<Row> {
    let mod_three = "`Mod` + 3 fingers does what 4 fingers do";
    vec![
        walk("`Mod+Return`", Anywhere, "exec-terminal"),
        walk("`Mod+D`", Anywhere, "exec-launcher"),
        walk("`Mod+L`", Anywhere, "spawn swaylock -f -c 000000 -kl"),
        walk(
            "`Shift+Print`",
            Anywhere,
            "spawn grim -g \"$(slurp -d)\" - | wl-copy",
        ),
        walk(
            "`Ctrl+Print`",
            Anywhere,
            "spawn driftwm msg screenshot window -o - | wl-copy",
        ),
        walk("`Mod+Ctrl+Shift+Q`", Anywhere, "quit"),
        walk("`Mod+Q`", Anywhere, "close-window"),
        walk("`Mod+Shift+Q`", Anywhere, "suspend-window"),
        walk("`Mod+M`", Anywhere, "maximize-window-snapped"),
        walk("`Mod+Shift+M`", Anywhere, "maximize-window"),
        walk("`Mod+F`", Anywhere, "toggle-fullscreen"),
        walk("`Mod+T`", Anywhere, "toggle-pin-to-screen"),
        walk("`Mod+Shift` + arrow", Anywhere, "move-to-snap <dir>"),
        walk("`Mod+Ctrl` + arrow", Anywhere, "resize-to-snap <dir>"),
        walk("`Mod+Alt` + arrow", Anywhere, "send-to-output <dir>"),
        walk("`Mod` + arrow", Anywhere, "focus-nearest <dir>"),
        walk("`Mod+Ctrl+Shift` + arrow", Anywhere, "pan-viewport <dir>"),
        walk("`Alt+Tab`", Anywhere, "cycle-windows forward"),
        walk("`Alt+Shift+Tab`", Anywhere, "cycle-windows backward"),
        walk("`Mod+C`", Anywhere, "center-window"),
        walk("`Mod+X`", Anywhere, "focus-center"),
        walk("`Mod+A`", Anywhere, "home-toggle"),
        walk("`Mod+W`", Anywhere, "zoom-to-fit"),
        walk("`Mod+Shift+W`", Anywhere, "zoom-to-fit-snapped"),
        walk("`Mod+1` to `Mod+4`", Anywhere, "go-to-bookmark <n>"),
        walk(
            "`Mod+Shift+1` to `Mod+Shift+4`",
            Anywhere,
            "set-bookmark <n>",
        ),
        walk("`Mod+=`", Anywhere, "zoom-in"),
        walk("`Mod+-`", Anywhere, "zoom-out"),
        walk("`Mod+0`", Anywhere, "zoom-reset"),
        // Text consoles are switched to before any binding is looked up.
        walk("`Ctrl+Alt+F1` to `F12`", Anywhere, "none"),
        walk("`Mod` + drag", Anywhere, "pan-viewport"),
        walk("`Mod+Ctrl` + drag", Anywhere, "focus-nearest"),
        walk("`Mod` + wheel", Anywhere, "zoom"),
        walk("`Mod` + middle click", OnWindow, "fill-window"),
        walk("`Alt` + drag", OnWindow, "move-window"),
        walk("`Alt+Shift` + drag", OnWindow, "move-snapped-windows"),
        walk(
            "`Alt` + right button drag",
            OnWindow,
            "resize-window-snapped",
        ),
        walk("`Alt+Shift` + right button drag", OnWindow, "resize-window"),
        walk("`Alt` + middle click", OnWindow, "maximize-window-snapped"),
        walk("`Alt` + 3-finger swipe", OnWindow, "resize-window-snapped"),
        row(
            "`Alt` + left button there moves the window",
            Mouse("alt+left"),
            OnWindow,
            Alt,
            "move-window",
        ),
        row(
            "`Alt` + 3-finger swipe resizes it",
            Gesture("alt+3-finger-swipe"),
            OnWindow,
            Alt,
            "resize-window-snapped",
        ),
        row(
            "No key is set for `send-to-output`",
            NoKey,
            Anywhere,
            Alt,
            "send-to-output",
        ),
        row(
            "no button for `fill-window`",
            NoButton,
            Anywhere,
            Alt,
            "fill-window",
        ),
        row(
            "`Print`",
            Key("Print"),
            Anywhere,
            Super,
            "spawn grim - | wl-copy",
        ),
        row(
            "drag the empty canvas",
            Mouse("left"),
            OnCanvas,
            Super,
            "pan-viewport",
        ),
        row(
            "wheel over the empty canvas",
            Mouse("wheel-scroll"),
            OnCanvas,
            Super,
            "zoom",
        ),
        trackpad("scroll with 2 fingers", OnCanvas, "pan-viewport"),
        trackpad("swipe with 3 fingers", Anywhere, "pan-viewport"),
        trackpad("pinch with 3 fingers", Anywhere, "zoom"),
        trackpad("pinch with 2 fingers", OnCanvas, "zoom"),
        // Over a window it goes to the app.
        trackpad("pinch with 2 fingers", OnWindow, "none"),
        trackpad("swipe with 4 fingers", Anywhere, "focus-nearest"),
        trackpad("pinch in with 4 fingers", Anywhere, "zoom-to-fit"),
        trackpad("pinch out with 4 fingers", Anywhere, "home-toggle"),
        trackpad("rest 4 fingers", Anywhere, "focus-center"),
        trackpad(
            "tap with 3 fingers, then swipe with 3",
            OnWindow,
            "move-window",
        ),
        row(
            mod_three,
            Gesture("mod+3-finger-swipe"),
            Anywhere,
            Super,
            "focus-nearest",
        ),
        row(
            mod_three,
            Gesture("mod+3-finger-pinch-in"),
            Anywhere,
            Super,
            "zoom-to-fit",
        ),
        row(
            mod_three,
            Gesture("mod+3-finger-pinch-out"),
            Anywhere,
            Super,
            "home-toggle",
        ),
        row(
            mod_three,
            Gesture("mod+3-finger-hold"),
            Anywhere,
            Super,
            "focus-center",
        ),
        touchscreen("swipe with 1 finger", OnCanvas, "pan-viewport"),
        touchscreen("swipe with 3 fingers", Anywhere, "pan-viewport"),
        touchscreen("pinch with 3 fingers", Anywhere, "zoom"),
        touchscreen("pinch with 2 fingers", OnCanvas, "zoom"),
        touchscreen("swipe with 2 fingers", OnCanvas, "pan-viewport"),
        touchscreen("swipe with 4 fingers", Anywhere, "focus-nearest"),
        touchscreen("swipe with 5 fingers", Anywhere, "focus-nearest"),
        touchscreen("pinch in with 4 fingers", Anywhere, "zoom-to-fit"),
        touchscreen("pinch in with 5 fingers", Anywhere, "zoom-to-fit"),
        touchscreen("pinch out with 4 fingers", Anywhere, "home-toggle"),
        touchscreen("pinch out with 5 fingers", Anywhere, "home-toggle"),
    ]
}

const TO_BIND: &str = "a touchscreen gesture with no default, to bind";
const TO_THE_APP: &str = "touches that go to the app, of no one gesture type";

/// Phrases of a page with a count of fingers that is no binding the walk reads,
/// each with why; when a page drops one, drop its entry.
const NOT_BINDINGS: [(&str, &str); 12] = [
    (
        "gestures with 3 or 4 fingers",
        "the gestures that a nested driftwm never gets",
    ),
    (
        "Two fingers, a drag and the wheel",
        "the lead of a list item whose sentences name each",
    ),
    (
        "as 3 fingers have",
        "a default the test does not read: the tap and the double tap with 3 fingers",
    ),
    (
        "Swipes and pinches with 3 and 4 fingers",
        "a default the test does not read: the touchscreen's are the trackpad's",
    ),
    ("one and two fingers over a window", TO_THE_APP),
    ("One or two fingers over a window", TO_THE_APP),
    ("Swipe in a direction, 3 fingers", TO_BIND),
    ("Pinch in or out, 3 fingers", TO_BIND),
    (
        "Swipe in a direction over the empty canvas, 1 or 2 fingers",
        TO_BIND,
    ),
    ("Pinch in or out over the empty canvas, 2 fingers", TO_BIND),
    ("Tap or double tap, 4 fingers", TO_BIND),
    ("Tap or double tap, 5 fingers", TO_BIND),
];

const MODIFIER: &str = "(?:Mod|Super|Alt|Ctrl|Shift)";

static MODIFIERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^{MODIFIER}(?:\+{MODIFIER})*$")).unwrap());

static WHOLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^(?:{MODIFIER}\+)+[^+\s]+$")).unwrap());

const NUMBER_WORDS: [&str; 5] = ["one", "two", "three", "four", "five"];

static NUMBER: LazyLock<String> = LazyLock::new(|| format!(r"\d+|{}", NUMBER_WORDS.join("|")));

/// The gestures that `<name> with N fingers` reads, as the pages write them,
/// each with the words that may follow its name. The words joined by hyphens
/// are the config's name after the count (pinch in with 4 fingers is
/// `4-finger-pinch-in`).
const NAMES_WITH: [(&str, &[&str]); 4] = [
    ("swipe", &["up", "down", "left", "right"]),
    ("pinch", &["in", "out"]),
    ("hold", &[]),
    ("scroll", &[]),
];

/// The gestures that `N-finger <name>` reads besides those.
const NAMES_AFTER_COUNT: [&str; 2] = ["tap", "doubletap swipe"];

/// The other forms, with the config's name after the count: to rest fingers is
/// to hold them, and a tap and then a swipe is a double tap swipe.
const OTHER_FORMS: [(&str, &str); 2] = [
    ("rest N fingers", "hold"),
    (
        "tap with N fingers and then swipe with N",
        "doubletap-swipe",
    ),
];

/// The names of `NAMES_WITH`, each also with each word that may follow it.
fn names_with() -> Vec<String> {
    NAMES_WITH
        .iter()
        .flat_map(|(name, after)| {
            std::iter::once(name.to_string())
                .chain(after.iter().map(move |w| format!("{name} {w}")))
        })
        .collect()
}

fn after_count_names() -> Vec<String> {
    names_with()
        .into_iter()
        .chain(NAMES_AFTER_COUNT.map(String::from))
        .collect()
}

/// `names` as the alternatives of a regex, the longest first, so that
/// `swipe up` is not read as `swipe`.
fn alternatives(names: &[String]) -> String {
    let mut names = names.to_vec();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names
        .iter()
        .map(|name| name.replace(' ', r"\s+"))
        .collect::<Vec<_>>()
        .join("|")
}

/// Items in words: `a, b or c` for `last` "or".
fn list(items: &[&str], last: &str) -> String {
    match items.split_last() {
        Some((final_item, rest)) if !rest.is_empty() => {
            format!("{} {last} {final_item}", rest.join(", "))
        }
        _ => items.join(""),
    }
}

/// A gesture in words, in one of the forms of `GESTURE_FORMS`.
static GESTURE: LazyLock<String> = LazyLock::new(|| {
    format!(
        concat!(
            r"(?i:tap\s+with\s+(?<tap>{n})\s+fingers?,?\s+(?:and\s+)?then\s+swipe\s+with\s+(?<then>{n})(?:\s+fingers?)?",
            r"|(?<n>{n})-finger\s+(?<kind>{after_count})",
            r"|(?<verb>{with})\s+with\s+(?<with>{n})\s+fingers?",
            r"|rest\s+(?<rest>{n})\s+fingers?)",
        ),
        n = NUMBER.as_str(),
        after_count = alternatives(&after_count_names()),
        with = alternatives(&names_with()),
    )
});

/// The forms of a gesture in words that the walk reads, for the messages.
static GESTURE_FORMS: LazyLock<String> = LazyLock::new(|| {
    let with: Vec<String> = NAMES_WITH
        .iter()
        .map(|(name, after)| match after {
            [] => name.to_string(),
            _ => format!("{name} (or {name} {})", list(after, "or")),
        })
        .collect();
    let with: Vec<&str> = with.iter().map(String::as_str).collect();
    let mut forms = vec![format!("{} with N fingers", list(&with, "or"))];
    forms.extend(OTHER_FORMS.map(|(form, _)| form.to_string()));
    forms.push(format!(
        "N-finger before one of those names or before {}",
        list(&NAMES_AFTER_COUNT, "or")
    ));
    forms.join("; ")
});

/// The words after ` + ` that name a trigger. A trigger ends at a word end but
/// not at a hyphen: `wheel-up` is not `wheel`.
static TRIGGER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        concat!(
            r"^(?<trigger>{gesture}",
            r"|(?<button>left|right|middle) (?:mouse )?(?:button(?:[ -]drag)?|click|drag)s?",
            r"|(?<buttons>(?:up|down|left|right|middle)(?:(?:,| or| and) (?:up|down|left|right|middle))+ (?:mouse )?(?:button|click|drag)s?)",
            r"|drag|wheel|scroll|arrows?",
            r"|(?<dirs>(?:up|down|left|right)(?:(?:,| or| and) (?:up|down|left|right))*)",
            r")(?:[^\w-]|$)",
        ),
        gesture = GESTURE.as_str()
    ))
    .unwrap()
});

/// A gesture in words in a sentence, or `or with N`, with or without "fingers",
/// which goes on with the gesture before it.
static PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\b(?:{}|(?i:or\s+with\s+(?<more>{})(?<fingers>\s+fingers?)?))\b",
        GESTURE.as_str(),
        NUMBER.as_str()
    ))
    .unwrap()
});

/// A count of fingers, the mark of a gesture told in words.
static FINGERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:{})(?:\s+|-)fingers?\b",
        NUMBER.as_str()
    ))
    .unwrap()
});

/// The words that say where a gesture starts.
const PLACE_WORDS: &str = concat!(
    r"(?<anywhere>anywhere)",
    r"|(?:over|on)\s+the\s+empty\s+(?<canvas>canvas)",
    r"|(?:over|on)\s+a\s+(?<window>window)",
);

/// The words that name a device or both: "touchscreens", "the trackpad and on
/// a touchscreen".
const DEVICE_WORDS: &str = concat!(
    r"(?:trackpad|touchscreen)s?",
    r"(?:\s+(?:and|or)\s+(?:on\s+)?(?:(?:the|a)\s+)?(?:trackpad|touchscreen)s?)?",
);

/// `or with N` or `or N` right after a gesture, which goes on with it.
static OR_ITEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^\s*,?\s+or\s+(?<with>with\s+)?(?<count>{})\b(?<fingers>(?:\s+|-)fingers?)?",
        NUMBER.as_str()
    ))
    .unwrap()
});

/// The end of the text before a gesture when a gesture verb there has no count
/// of its own: "a swipe or a " before "pinch with 3 fingers".
static LONE_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:\b(?:a|an|the)\s+)?\b(?<verb>swipe|pinch|hold|tap|scroll|rest)",
        r"(?:\s+(?:in|out|up|down|left|right))?(?:,?\s+(?:or|and|then))+\s+(?:(?:a|an|the)\s+)?$",
    ))
    .unwrap()
});

/// Link targets and bare links, where a count of fingers is no words.
/// A bare link ends before the marks that end its sentence.
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\]\([^)]*\)|https?://\S*[^\s.,;:!?>)]").unwrap());

/// "fingers" right after a code span, which then holds a count.
static FINGERS_AFTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:\s+|-)fingers?\b").unwrap());

/// The arrow keys, by the direction each gives `<dir>`.
const ARROWS: [(&str, &str); 4] = [
    ("up", "Up"),
    ("down", "Down"),
    ("left", "Left"),
    ("right", "Right"),
];

#[derive(PartialEq)]
enum Binding {
    Key(KeyCombo),
    Mouse(MouseBinding),
    Gesture(GestureBinding),
    Touch(GestureTrigger),
}

impl Binding {
    /// The action the bindings give it in `context`, as the config spells it,
    /// or "none". A key works in every context.
    fn action(&self, config: &Config, context: BindingContext) -> String {
        let action = match self {
            Binding::Key(combo) => config
                .iter_key_bindings()
                .find(|(bound, _)| *bound == combo)
                .map(|(_, action)| action.to_string()),
            Binding::Mouse(binding) => config.mouse.lookup(binding, context).map(|a| a.to_string()),
            Binding::Gesture(binding) => config
                .gestures
                .lookup(binding, context)
                .map(|a| a.to_string()),
            Binding::Touch(trigger) => config
                .touch_gestures
                .lookup(trigger, context)
                .map(|a| a.to_string()),
        };
        action.unwrap_or_else(|| "none".to_string())
    }
}

impl fmt::Display for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Binding::Key(combo) => write!(f, "key {combo}"),
            Binding::Mouse(binding) => write!(f, "mouse {binding}"),
            Binding::Gesture(binding) => write!(f, "gesture {binding}"),
            Binding::Touch(trigger) => write!(f, "touch {trigger}"),
        }
    }
}

const CONTEXTS: [BindingContext; 3] = [Anywhere, OnWindow, OnCanvas];

/// Where a binding of `context` starts, as the pages say it.
fn place(context: BindingContext) -> &'static str {
    match context {
        Anywhere => "anywhere",
        OnWindow => "over a window",
        OnCanvas => "over the empty canvas",
    }
}

/// The places of `contexts` in words.
fn places(contexts: &[BindingContext]) -> String {
    let named: Vec<&str> = CONTEXTS
        .into_iter()
        .filter(|context| contexts.contains(context))
        .map(place)
        .collect();
    list(&named, "and")
}

/// The contexts a mention names by where it says a gesture starts: "anywhere"
/// is all three.
fn named_contexts(context: Option<BindingContext>) -> Vec<BindingContext> {
    match context {
        None => Vec::new(),
        Some(Anywhere) => CONTEXTS.to_vec(),
        Some(context) => vec![context],
    }
}

/// What the default bindings give a binding, by where it starts.
fn defaults_of(binding: &Binding, config: &Config) -> String {
    let give = |context| binding.action(config, context);
    let anywhere = give(Anywhere);
    let mut given: Vec<String> = [OnWindow, OnCanvas]
        .into_iter()
        .filter(|context| give(*context) != anywhere)
        .map(|context| format!("`{}` {}", give(context), place(context)))
        .collect();
    let elsewhere = if given.is_empty() {
        "anywhere"
    } else {
        "anywhere else"
    };
    given.push(format!("`{anywhere}` {elsewhere}"));
    given.join(", ")
}

/// Bindings, each with what it puts in for a placeholder of the action.
type Bindings = Vec<(Binding, Option<(&'static str, String)>)>;

fn key_combo(text: &str, mod_key: ModKey) -> Result<KeyCombo, String> {
    let mut combo = parse_key_combo(text, mod_key)?;
    // As the config does with what it reads, so `Mod+F` is the `f` it binds.
    combo.normalize();
    Ok(combo)
}

fn arrow_keys(mods: &str, directions: &[&str], mod_key: ModKey) -> Result<Bindings, String> {
    ARROWS
        .iter()
        .filter(|(dir, _)| directions.contains(dir))
        .map(|&(dir, key)| {
            let combo = key_combo(&format!("{mods}+{key}"), mod_key)?;
            Ok((Binding::Key(combo), Some(("<dir>", dir.to_string()))))
        })
        .collect()
}

fn number(count: &str) -> u32 {
    match NUMBER_WORDS
        .iter()
        .position(|word| word.eq_ignore_ascii_case(count))
    {
        Some(i) => i as u32 + 1,
        None => count.parse().expect("NUMBER is digits or a word"),
    }
}

/// The count of fingers of a gesture in words, and the trigger's name after the
/// count (`pinch-in`); `None` for `or with N fingers`.
fn gesture(caps: &Captures) -> Option<Result<(u32, String), String>> {
    let count = |name: &str| caps.name(name).map(|m| number(m.as_str()));
    let words = |name: &str| {
        caps[name]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase()
    };
    if let (Some(tap), Some(then)) = (count("tap"), count("then")) {
        return Some(if tap == then {
            Ok((tap, "doubletap-swipe".to_string()))
        } else {
            Err("the swipe after a tap takes as many fingers".to_string())
        });
    }
    count("n")
        .map(|n| (n, words("kind")))
        .or_else(|| count("with").map(|n| (n, words("verb"))))
        .or_else(|| count("rest").map(|n| (n, "hold".to_string())))
        .map(Ok)
}

/// The binding a gesture in words names on `device`, with a span of modifiers
/// in front or none, read by the config's own parsers.
fn gesture_binding(
    mods: Option<&str>,
    (fingers, name): (u32, String),
    device: Device,
    mod_key: ModKey,
) -> Result<Binding, String> {
    let trigger = match name.as_str() {
        // The mouse trigger of the trackpad's scroll, which takes two fingers.
        "scroll" if device == Trackpad && fingers == 2 => "trackpad-scroll".to_string(),
        "scroll" => return Err("a scroll is with 2 fingers on the trackpad".to_string()),
        _ => format!("{fingers}-finger-{name}"),
    };
    let text = mods.map_or(trigger.clone(), |mods| format!("{mods}+{trigger}"));
    match device {
        Trackpad if name == "scroll" => parse_mouse_binding(&text, mod_key).map(Binding::Mouse),
        Trackpad => parse_gesture_binding(&text, mod_key).map(Binding::Gesture),
        Touchscreen => parse_touch_trigger(&text).map(Binding::Touch),
    }
}

/// A row's label read whole as a gesture in words.
fn words(label: &str, device: Device, mod_key: ModKey) -> Result<Binding, String> {
    static WHOLE_GESTURE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("^(?:{})$", GESTURE.as_str())).unwrap());
    let caps = WHOLE_GESTURE
        .captures(label)
        .ok_or_else(|| format!("write it as one of: {}", GESTURE_FORMS.as_str()))?;
    let read = gesture(&caps).expect("a whole gesture")?;
    gesture_binding(None, read, device, mod_key)
}

/// Two spans that differ only in the number at the end, or whose second is a
/// bare key (`F12`) that takes the first one's modifiers: the modifiers, the
/// key's name before the number, and the two numbers.
fn range<'a>(from: &'a str, to: &'a str) -> Option<(&'a str, &'a str, u32, u32)> {
    static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\D*)(\d+)$").unwrap());
    let (mods, first) = from.rsplit_once('+')?;
    let last = to
        .strip_prefix(mods)
        .and_then(|key| key.strip_prefix('+'))
        .unwrap_or(to);
    let (first, last) = (NUMBERED.captures(first)?, NUMBERED.captures(last)?);
    let name = first.get(1).unwrap().as_str();
    let (low, high) = (first[2].parse().ok()?, last[2].parse().ok()?);
    (&last[1] == name && low < high).then_some((mods, name, low, high))
}

/// The bindings a combo as the pages write it names.
fn bindings(combo: &str, mod_key: ModKey) -> Result<Bindings, String> {
    static COMBO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^`(?<span>[^`]+)`(?: \+ (?<words>.+)| to `(?<to>[^`]+)`)?$").unwrap()
    });
    let all = ARROWS.map(|(dir, _)| dir);
    let caps = COMBO
        .captures(combo)
        .ok_or("write it as `Mod+F`, as `Mod` + drag or as `Mod+1` to `Mod+4`")?;
    let span = &caps["span"];
    if let Some(to) = caps.name("to") {
        let (mods, name, low, high) = range(span, to.as_str()).ok_or("the ends are no range")?;
        return (low..=high)
            .map(|n| {
                let combo = key_combo(&format!("{mods}+{name}{n}"), mod_key)?;
                Ok((Binding::Key(combo), Some(("<n>", n.to_string()))))
            })
            .collect();
    }
    let Some(words) = caps.name("words").map(|m| m.as_str()) else {
        let (mods, key) = span.rsplit_once('+').ok_or("a key alone is a pin")?;
        let key = match key {
            "arrow" => return arrow_keys(mods, &all, mod_key),
            "=" => "equal",
            "-" => "minus",
            key => key,
        };
        let combo = key_combo(&format!("{mods}+{key}"), mod_key)?;
        return Ok(vec![(Binding::Key(combo), None)]);
    };
    let t = TRIGGER
        .captures(words)
        .filter(|t| &t["trigger"] == words)
        .ok_or_else(|| format!("no trigger in '{words}'"))?;
    let mouse = |button: &str| -> Result<Bindings, String> {
        let binding = parse_mouse_binding(&format!("{span}+{button}"), mod_key)?;
        Ok(vec![(Binding::Mouse(binding), None)])
    };
    if let Some(read) = gesture(&t) {
        return Ok(vec![(
            gesture_binding(Some(span), read?, Trackpad, mod_key)?,
            None,
        )]);
    }
    if let Some(button) = t.name("button") {
        return mouse(button.as_str());
    }
    if t.name("buttons").is_some() {
        return Err("a list of buttons: name one button".to_string());
    }
    if let Some(dirs) = t.name("dirs") {
        let named: Vec<&str> = dirs.as_str().split([',', ' ']).collect();
        return arrow_keys(span, &named, mod_key);
    }
    match words {
        "drag" => mouse("left"),
        "wheel" => mouse("wheel-scroll"),
        "scroll" => mouse("trackpad-scroll"),
        "arrow" | "arrows" => arrow_keys(span, &all, mod_key),
        _ => unreachable!("TRIGGER names no other trigger: {words}"),
    }
}

/// The bindings a row is about with `mod_key` as Mod.
fn read_row(row: &Row, mod_key: ModKey) -> Result<Bindings, String> {
    let one = |binding: Result<Binding, String>| binding.map(|b| vec![(b, None)]);
    match row.reads {
        Walk => bindings(row.label, mod_key),
        Words(device) => one(words(row.label, device, mod_key)),
        Key(text) => one(key_combo(text, mod_key).map(Binding::Key)),
        Mouse(text) => one(parse_mouse_binding(text, mod_key).map(Binding::Mouse)),
        Gesture(text) => one(parse_gesture_binding(text, mod_key).map(Binding::Gesture)),
        NoKey | NoButton => Ok(Vec::new()),
    }
}

/// The bindings a row is about with its own Mod key.
fn names(row: &Row) -> Result<Vec<Binding>, String> {
    read_row(row, row.mod_key).map(|b| b.into_iter().map(|(b, _)| b).collect())
}

/// A row as the messages name it: rows may share a label.
fn title(row: &Row) -> String {
    match row.reads {
        Words(device) => format!("{} ({device:?}, {:?})", row.label, row.context),
        _ => format!("{} ({:?})", row.label, row.context),
    }
}

/// The default bindings with `mod_key` as Mod: for Alt, those driftwm starts
/// with in a window on another desktop.
fn defaults(mod_key: ModKey) -> Config {
    let config = match mod_key {
        Super => Config::default(),
        Alt => {
            Config::from_toml_collect_for("", true)
                .expect("an empty config parses")
                .0
        }
        ModKey::Mod3 => panic!("no row is about mod3"),
    };
    assert_eq!(config.mod_key, mod_key);
    config
}

/// A sentence that no key, or no button, runs the action: it names the action,
/// and the bindings of that kind do not run it.
fn unbound(row: &Row, config: &Config) -> Result<(), String> {
    if !ACTION_NAMES.iter().any(|(name, _)| *name == row.action) || !row.label.contains(row.action)
    {
        return Err(format!("the phrase names no action `{}`", row.action));
    }
    let runs = |action: String| action.split_whitespace().next() == Some(row.action);
    let mut bound: Vec<String> = match row.reads {
        NoKey => config
            .iter_key_bindings()
            .filter(|(_, action)| runs(action.to_string()))
            .map(|(combo, _)| format!("key {combo}"))
            .chain(
                config
                    .iter_tap_bindings()
                    .filter(|(_, action)| runs(action.to_string()))
                    .map(|(mods, _)| format!("tap {mods}")),
            )
            .collect(),
        _ => [
            &config.mouse.on_window,
            &config.mouse.on_canvas,
            &config.mouse.anywhere,
        ]
        .into_iter()
        .flatten()
        .filter(|(_, action)| runs(action.to_string()))
        .map(|(binding, _)| format!("mouse {binding}"))
        .collect(),
    };
    bound.sort();
    if bound.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the default bindings run it from {}",
            bound.join(", ")
        ))
    }
}

/// Whether `config` gives the row's action in each of `contexts`.
fn check(row: &Row, contexts: &[BindingContext], config: &Config) -> Result<(), String> {
    if matches!(row.reads, NoKey | NoButton) {
        return unbound(row, config);
    }
    let bindings =
        read_row(row, row.mod_key).map_err(|e| format!("the test cannot read it: {e}"))?;
    if row.context != Anywhere
        && bindings
            .iter()
            .any(|(binding, _)| matches!(binding, Binding::Key(_)))
    {
        return Err("a key works anywhere: the row's context is Anywhere".to_string());
    }
    gives(&bindings, row.action, contexts, config)
}

/// Whether `config` gives `action`, with each binding's placeholder filled, for
/// each of `bindings` in each of `contexts`. A key gives the same in each, so it
/// fails once.
fn gives(
    bindings: &Bindings,
    action: &str,
    contexts: &[BindingContext],
    config: &Config,
) -> Result<(), String> {
    let wrong: Vec<String> = bindings
        .iter()
        .filter_map(|(binding, fill)| {
            let want = fill
                .as_ref()
                .map_or(action.to_string(), |(placeholder, value)| {
                    action.replace(placeholder, value)
                });
            contexts
                .iter()
                .map(|&context| (context, binding.action(config, context)))
                .find(|(_, got)| *got != want)
                .map(|(context, got)| {
                    format!("{binding} gives `{got}` {}, not `{want}`", place(context))
                })
        })
        .collect();
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(wrong.join("; "))
    }
}

struct Mention {
    /// `page:line`
    at: String,
    /// As the walk reads it, or from the span on when no trigger follows ` + `.
    text: String,
    /// Where the page says a gesture in words starts, when it says so.
    context: Option<BindingContext>,
    /// The bindings it names with Super as Mod; `None` when no trigger
    /// follows ` + `.
    bindings: Option<Result<Vec<Binding>, String>>,
}

fn page_name(path: &std::path::Path) -> String {
    path.strip_prefix(repo()).unwrap().display().to_string()
}

/// A page as the walks and the checks read it: the lines of fences and
/// generated blocks emptied, so a line keeps its number, and the marks of
/// quotes and of emphasis outside code made spaces, so a phrase wraps over them
/// and every offset stays.
fn prepare(name: &str, markdown: &str) -> (String, String) {
    // Marker lines included, counted from 1.
    let mut skipped: Vec<RangeInclusive<usize>> = fences(markdown)
        .iter()
        .map(|fence| fence.line - 1..=fence.line + fence.body.lines().count())
        .collect();
    skipped.extend(
        generated_blocks(markdown)
            .iter()
            .map(|block| block.line..=block.line + block.body.lines().count() + 1),
    );
    let lines: Vec<String> = markdown
        .lines()
        .enumerate()
        .map(|(i, line)| {
            let indent = &line[..line.len() - line.trim_start().len()];
            if skipped.iter().any(|lines| lines.contains(&(i + 1))) {
                String::new()
            } else if let Some(quoted) = line.trim_start().strip_prefix('>') {
                format!("{indent} {quoted}")
            } else {
                line.to_string()
            }
        })
        .collect();
    let text = lines.join("\n");
    // Code and links keep their marks: a `_` in a URL is no emphasis.
    let kept: Vec<Range<usize>> = inline_spans(&text)
        .into_iter()
        .map(|span| span.range)
        .chain(LINK.find_iter(&text).map(|link| link.range()))
        .collect();
    let marks = text.as_bytes();
    let mut bytes = marks.to_vec();
    let in_word = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let space = |b: Option<&u8>| b.is_none_or(u8::is_ascii_whitespace);
    let mut at = 0;
    while at < marks.len() {
        let end = at
            + marks[at..]
                .iter()
                .take_while(|b| matches!(b, b'*' | b'_'))
                .count();
        if end == at {
            at += 1;
            continue;
        }
        let (before, after) = (at.checked_sub(1).and_then(|i| marks.get(i)), marks.get(end));
        // A run of marks is emphasis when it holds `**` or ends a word or a
        // space on one side only: not `_` in snake_case, nor `2 * 3`.
        if (marks[at..end].windows(2).any(|pair| pair == b"**")
            || in_word(before) != in_word(after)
            || space(before) != space(after))
            && !kept.iter().any(|range| range.start < end && at < range.end)
        {
            bytes[at..end].fill(b' ');
        }
        at = end;
    }
    (
        name.to_string(),
        String::from_utf8(bytes).expect("only ASCII marks made spaces"),
    )
}

fn pages() -> Vec<(String, String)> {
    readme_and_docs()
        .iter()
        .map(|path| prepare(&page_name(path), &read(path)))
        .collect()
}

fn walk_pages(pages: &[(String, String)]) -> Vec<Mention> {
    static SPACED_PLUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\+\s*").unwrap());
    static RANGE_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^to `([^`]+)`").unwrap());
    let mut mentions = Vec::new();
    for (page, markdown) in pages {
        for span in inline_spans(markdown) {
            let combo = SPACED_PLUS.replace_all(&span.text, "+");
            let after = collapsed(&span.after);
            let text = if MODIFIERS.is_match(&combo) {
                let Some(words) = after.strip_prefix('+') else {
                    continue;
                };
                let words = words.trim_start();
                match TRIGGER.captures(words) {
                    Some(t) => format!("`{combo}` + {}", &t["trigger"]),
                    None => {
                        mentions.push(Mention {
                            at: format!("{page}:{}", span.line),
                            text: format!("`{combo}` + {words}"),
                            context: None,
                            bindings: None,
                        });
                        continue;
                    }
                }
            } else if WHOLE.is_match(&combo) {
                match RANGE_END.captures(&after) {
                    Some(end) if range(&combo, &end[1]).is_some() => {
                        format!("`{combo}` to `{}`", &end[1])
                    }
                    _ => format!("`{combo}`"),
                }
            } else {
                continue;
            };
            let read = bindings(&text, Super).map(|b| b.into_iter().map(|(b, _)| b).collect());
            mentions.push(Mention {
                at: format!("{page}:{}", span.line),
                text,
                context: None,
                bindings: Some(read),
            });
        }
    }
    mentions
}

/// Where the sentence, the table cell or the list item that holds `at` starts.
/// "e.g.", "i.e." and marks in `skipped` (code, link targets) end no sentence.
fn sentence_start(text: &str, at: usize, skipped: &[Range<usize>]) -> usize {
    static BREAK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?<abbr>\b(?:e\.g|i\.e)\.)|[.!?](?:\s|$)|[;|]|\n\s*\n(?:\s*-\s)?|\n\s*-\s")
            .unwrap()
    });
    BREAK
        .captures_iter(&text[..at])
        .map(|m| (m.name("abbr").is_some(), m.get(0).unwrap()))
        .filter(|(abbr, m)| !abbr && !skipped.iter().any(|range| range.contains(&m.start())))
        .last()
        .map_or(0, |(_, m)| m.end())
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// The last words of `text[start..end]`, as a message quotes them.
fn lead(text: &str, start: usize, end: usize) -> String {
    let lead = collapsed(&text[start..end]);
    let words: Vec<&str> = lead.split_whitespace().collect();
    words[words.len().saturating_sub(6)..].join(" ")
}

/// The context the place of `PLACE_WORDS` in a match names, if it has one.
fn context_of(caps: &Captures) -> Option<BindingContext> {
    [
        ("anywhere", Anywhere),
        ("canvas", OnCanvas),
        ("window", OnWindow),
    ]
    .into_iter()
    .find(|(name, _)| caps.name(name).is_some())
    .map(|(_, context)| context)
}

/// The devices that words of `DEVICE_WORDS` name.
fn devices_named(words: &str) -> Vec<Device> {
    let words = words.to_lowercase();
    [("trackpad", Trackpad), ("touchscreen", Touchscreen)]
        .into_iter()
        .filter(|(word, _)| words.contains(word))
        .map(|(_, device)| device)
        .collect()
}

struct Told {
    /// Empty when the words don't say.
    devices: Vec<Device>,
    context: Option<BindingContext>,
    end: usize,
}

/// What the words right after a gesture tell. A device may come before or
/// after the place, and a link target before both.
fn told_after(rest: &str) -> Told {
    static TOLD: LazyLock<Regex> = LazyLock::new(|| {
        let on = format!(r"\s*,?\s*on\s+(?:(?:the|a)\s+)?{DEVICE_WORDS}\b");
        Regex::new(&format!(
            r"(?i)^(?:\]\([^)]*\))?(?<device>{on})?(?:\s*,?\s*(?:{PLACE_WORDS})\b)?(?<later>{on})?"
        ))
        .unwrap()
    });
    let told = TOLD.captures(rest).expect("each part is optional");
    Told {
        devices: told
            .name("device")
            .or(told.name("later"))
            .map_or(Vec::new(), |words| devices_named(words.as_str())),
        context: context_of(&told),
        end: told.get(0).unwrap().end(),
    }
}

/// An `or with N` or `or N` right after a gesture: N for `or N` (the walk reads
/// `or with N` as a phrase of its own), and what the words after it tell, with
/// their end counted from the start of `rest`.
fn or_item(rest: &str) -> Option<(Option<u32>, Told)> {
    let or = OR_ITEM.captures(rest)?;
    let after = or.get(0).unwrap().end();
    let mut told = told_after(&rest[after..]);
    let count = &or["count"];
    let alone = or.name("with").is_none();
    // "Fingers" make `or N` a count of its own, and a number word may start
    // other words: "or one of the arrows", "or one `Mod` + arrow".
    if alone
        && (or.name("fingers").is_some()
            || (told.end == 0
                && !count.starts_with(|c: char| c.is_ascii_digit())
                && !rest[after..]
                    .trim_start()
                    .chars()
                    .next()
                    .is_none_or(|c| ".,;:!?)|".contains(c))))
    {
        return None;
    }
    told.end += after;
    Some((alone.then(|| number(count)), told))
}

/// Where the words before a gesture in its sentence say it starts: a place
/// right before it, else a place that opens the sentence, after a device or
/// not ("Trackpad:", "On the trackpad,").
fn told_before(before: &str) -> Option<BindingContext> {
    static RIGHT_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)\b(?:{PLACE_WORDS})\s*,?\s*(?:(?:a|an|the)\s+)?$"
        ))
        .unwrap()
    });
    static OPENING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)^\s*(?:(?:on\s+(?:(?:the|a)\s+)?)?{DEVICE_WORDS}\s*[,:]?\s*)?(?:{PLACE_WORDS})\b"
        ))
        .unwrap()
    });
    RIGHT_BEFORE
        .captures(before)
        .or_else(|| OPENING.captures(before))
        .and_then(|place| context_of(&place))
}

/// The devices the last device words in `text` name.
fn last_devices(text: &str) -> Option<Vec<Device>> {
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"(?i)\b{DEVICE_WORDS}\b")).unwrap());
    WORDS
        .find_iter(text)
        .last()
        .map(|words| devices_named(words.as_str()))
}

/// The header cell of the table column that holds `at`, when a table row does.
fn column_header<'t>(text: &str, at: usize, tables: &'t [Table]) -> Option<&'t str> {
    let line = line_of(text, at);
    let table = tables
        .iter()
        .find(|table| table.rows.iter().any(|(row, _)| *row == line))?;
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let column = text[line_start..at].replace(r"\|", "").matches('|').count();
    table.header.get(column.checked_sub(1)?).map(String::as_str)
}

/// The devices a gesture at `at` is told for when no words around it say:
/// those the header of its table column names, else the touchscreen in a
/// section about it, else the trackpad.
fn devices(text: &str, at: usize, tables: &[Table]) -> Vec<Device> {
    if let Some(named) = column_header(text, at, tables).and_then(last_devices) {
        return named;
    }
    let line = line_of(text, at) - 1;
    let mut sections: Vec<Heading> = Vec::new();
    for heading in headings(text).into_iter().take_while(|h| h.line < line) {
        sections.retain(|h| h.level < heading.level);
        sections.push(heading);
    }
    if sections
        .iter()
        .any(|h| h.text.to_lowercase().contains("touchscreen"))
    {
        vec![Touchscreen]
    } else {
        vec![Trackpad]
    }
}

/// The gestures told in words outside combos, one mention per device; the
/// problems (stray counts of fingers, counts in code, gesture verbs without a
/// count); and how many counts of fingers it looked at.
fn walk_words(pages: &[(String, String)], phrases: &[&str]) -> (Vec<Mention>, Vec<String>, usize) {
    let mut mentions = Vec::new();
    let mut problems = Vec::new();
    let mut fingers = 0;
    for (page, text) in pages {
        let spans = inline_spans(text);
        let skipped: Vec<Range<usize>> = spans
            .iter()
            .map(|span| span.range.clone())
            .chain(LINK.find_iter(text).map(|link| link.range()))
            .collect();
        let skip = |at: usize| skipped.iter().any(|range| range.contains(&at));
        let start_of = |at: usize| sentence_start(text, at, &skipped);
        let tables = tables(text);
        let mut read: Vec<Range<usize>> = phrases
            .iter()
            .flat_map(|phrase| phrase_ranges(text, phrase))
            .collect();
        // The end and the trigger's name of the last gesture, for `or with N`.
        let mut last: Option<(usize, String)> = None;
        for caps in PHRASE.captures_iter(text) {
            let whole = caps.get(0).unwrap().range();
            if skip(whole.start) {
                continue;
            }
            read.push(whole.clone());
            // The combo walk reads it.
            if after_combo(&text[..whole.start]) {
                continue;
            }
            let start = start_of(whole.start);
            if let Some(lone) = LONE_VERB.captures(&text[start..whole.start])
                && !read
                    .iter()
                    .any(|r| r.contains(&(start + lone.name("verb").unwrap().start())))
            {
                let from = start + lone.get(0).unwrap().start();
                problems.push(format!(
                    "{page}:{}: '{}': give each gesture its own count",
                    line_of(text, from),
                    collapsed(&text[from..whole.end]),
                ));
            }
            let found = match caps.name("more") {
                None => gesture(&caps).expect("PHRASE is a gesture or `or with`"),
                Some(count) => match &last {
                    Some((end, name)) if *end >= start => {
                        Ok((number(count.as_str()), name.clone()))
                    }
                    // A number alone after `or with` counts no fingers.
                    _ if caps.name("fingers").is_none() => continue,
                    _ => Err("`or with N fingers` follows no gesture of its sentence".to_string()),
                },
            };
            if let Ok((_, name)) = &found {
                last = Some((whole.end, name.clone()));
            }
            let told = told_after(&text[whole.end..]);
            let mut end = whole.end + told.end;
            let item = or_item(&text[end..]);
            // An `or` item's words are first of all its own, so what the
            // sentence says of the gesture itself wins over them.
            let before = &text[start..whole.start];
            let item_told = item.as_ref().map(|(_, item)| item);
            let context = told
                .context
                .or_else(|| told_before(before))
                .or(item_told.and_then(|item| item.context));
            let devices = [
                Some(told.devices),
                last_devices(before),
                item_told.map(|item| item.devices.clone()),
            ]
            .into_iter()
            .flatten()
            .find(|devices| !devices.is_empty())
            .unwrap_or_else(|| devices(text, whole.start, &tables));
            let mut reads = vec![(found.clone(), devices.clone(), context)];
            if let Some((Some(count), item)) = item
                && let Ok((_, name)) = &found
            {
                let item_devices = if item.devices.is_empty() {
                    devices
                } else {
                    item.devices
                };
                reads.push((
                    Ok((count, name.clone())),
                    item_devices,
                    item.context.or(context),
                ));
                end += item.end;
            }
            for (read, devices, context) in &reads {
                let context = *context;
                for &device in devices {
                    let read = read
                        .clone()
                        .and_then(|read| gesture_binding(None, read, device, Super));
                    mentions.push(Mention {
                        at: format!("{page}:{}", line_of(text, whole.start)),
                        text: collapsed(&text[whole.start..end]),
                        context,
                        bindings: Some(read.map(|binding| vec![binding])),
                    });
                }
            }
        }
        for count in FINGERS.find_iter(text) {
            let at = count.range();
            if skip(at.start) {
                continue;
            }
            fingers += 1;
            if after_combo(&text[..at.start])
                || read.iter().any(|r| r.start <= at.start && at.end <= r.end)
            {
                continue;
            }
            problems.push(format!(
                "{page}:{}: '{}' counts fingers in no gesture the test reads. Write it as one of: \
                 {forms}; \"or with N\" or \"or N\" after one of these. Or add the phrase to \
                 NOT_BINDINGS in tests/docs_keys_test.rs with why the test does not read it",
                line_of(text, at.start),
                lead(text, start_of(at.start), at.end),
                forms = GESTURE_FORMS.as_str(),
            ));
        }
        for span in &spans {
            if !span.text.is_empty()
                && span.text.bytes().all(|b| b.is_ascii_digit())
                && let Some(word) = FINGERS_AFTER.find(&span.after)
            {
                problems.push(format!(
                    "{page}:{}: '{}': write the count outside code",
                    span.line,
                    lead(
                        text,
                        start_of(span.range.start),
                        span.range.end + word.end()
                    ),
                ));
            }
        }
    }
    (mentions, problems, fingers)
}

/// The phrases of the pins and of `NOT_BINDINGS`, in which the walk of the
/// gestures in words reads no count of fingers.
fn covering(rows: &[Row]) -> Vec<&'static str> {
    rows.iter()
        .filter(|row| !matches!(row.reads, Walk | Words(_)))
        .map(|row| row.label)
        .chain(NOT_BINDINGS.iter().map(|(phrase, _)| *phrase))
        .collect()
}

/// Whether `before` ends in `` ` + ``, so that what comes next is the trigger
/// of a combo.
fn after_combo(before: &str) -> bool {
    before
        .trim_end()
        .strip_suffix('+')
        .is_some_and(|before| before.trim_end().ends_with('`'))
}

/// Where a page has `phrase`, with any whitespace between its words, as a
/// phrase of its own: not inside a word, and not right after `` ` + ``, where
/// it is part of a combo.
fn phrase_ranges(text: &str, phrase: &str) -> Vec<Range<usize>> {
    let words: Vec<String> = phrase.split_whitespace().map(regex::escape).collect();
    let pattern = Regex::new(&words.join(r"\s+")).unwrap();
    let in_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    pattern
        .find_iter(text)
        .filter(|m| {
            let before = &text[..m.start()];
            !after_combo(before)
                && !in_word(before.chars().next_back())
                && !in_word(text[m.end()..].chars().next())
        })
        .map(|m| m.range())
        .collect()
}

/// The rows with the bindings each one names with its own Mod key, read once.
struct Rows<'a> {
    rows: &'a [Row],
    names: Vec<Result<Vec<Binding>, String>>,
}

/// Why no row holds a mention.
enum Unheld {
    /// No row names these of its bindings, by their index.
    NoRow(Vec<usize>),
    /// These rows name its bindings, but none of them names them all.
    Apart(Vec<usize>),
    /// These rows name it, but none covers every context the page names.
    Elsewhere(Vec<usize>),
    /// The page names no context, and each of these rows names it.
    Unplaced(Vec<usize>),
}

impl<'a> Rows<'a> {
    fn new(rows: &'a [Row]) -> Self {
        Rows {
            rows,
            names: rows.iter().map(names).collect(),
        }
    }

    /// The bindings a row names, none when the test cannot read it.
    fn named(&self, row: usize) -> &[Binding] {
        self.names[row].as_deref().unwrap_or_default()
    }

    /// The contexts a row tells the action in: its own, and for a row of
    /// Anywhere also over a window and over the empty canvas, but not where
    /// another row with its Mod key names one of its bindings: that row states
    /// the exception there.
    fn coverage(&self, row: usize) -> Vec<BindingContext> {
        let this = &self.rows[row];
        if this.context != Anywhere {
            return vec![this.context];
        }
        CONTEXTS
            .into_iter()
            .filter(|&context| {
                context == Anywhere
                    || !(0..self.rows.len()).any(|other| {
                        other != row
                            && self.rows[other].mod_key == this.mod_key
                            && self.rows[other].context == context
                            && self
                                .named(other)
                                .iter()
                                .any(|b| self.named(row).contains(b))
                    })
            })
            .collect()
    }

    /// The row that holds a mention: one that names all its bindings and covers
    /// each context the mention names, or, when it names none, the only row
    /// that names them.
    fn holder(
        &self,
        bindings: &[Binding],
        context: Option<BindingContext>,
    ) -> Result<usize, Unheld> {
        let vouching: Vec<usize> = (0..self.rows.len())
            .filter(|&row| self.rows[row].mod_key == Super)
            .collect();
        let naming: Vec<usize> = vouching
            .iter()
            .copied()
            .filter(|&row| bindings.iter().all(|b| self.named(row).contains(b)))
            .collect();
        let told = named_contexts(context);
        let holding: Vec<usize> = naming
            .iter()
            .copied()
            .filter(|&row| {
                let covered = self.coverage(row);
                told.iter().all(|context| covered.contains(context))
            })
            .collect();
        if holding.len() == 1 || (!holding.is_empty() && !told.is_empty()) {
            return Ok(holding[0]);
        }
        if !holding.is_empty() {
            return Err(Unheld::Unplaced(holding));
        }
        if !naming.is_empty() {
            return Err(Unheld::Elsewhere(naming));
        }
        let unknown: Vec<usize> = (0..bindings.len())
            .filter(|&b| {
                !vouching
                    .iter()
                    .any(|&row| self.named(row).contains(&bindings[b]))
            })
            .collect();
        if !unknown.is_empty() {
            return Err(Unheld::NoRow(unknown));
        }
        Err(Unheld::Apart(
            vouching
                .into_iter()
                .filter(|&row| bindings.iter().any(|b| self.named(row).contains(b)))
                .collect(),
        ))
    }

    /// Where the pages name a row: the mentions it holds, or where a page has
    /// its phrase when it is a pin or the test cannot read it.
    fn named_at(
        &self,
        row: usize,
        mentions: &[Mention],
        pages: &[(String, String)],
    ) -> Vec<String> {
        let mut at: Vec<String> = match (&self.rows[row].reads, &self.names[row]) {
            (Walk | Words(_), Ok(_)) => mentions
                .iter()
                .filter(|m| {
                    matches!(&m.bindings, Some(Ok(bindings))
                        if matches!(self.holder(bindings, m.context), Ok(holder) if holder == row))
                })
                .map(|m| m.at.clone())
                .collect(),
            _ => pages
                .iter()
                .flat_map(|(page, text)| {
                    phrase_ranges(text, self.rows[row].label)
                        .into_iter()
                        .map(move |r| format!("{page}:{}", line_of(text, r.start)))
                })
                .collect(),
        };
        at.dedup();
        at
    }
}

/// How much the walks found on the pages.
struct Found {
    combos: usize,
    gestures: usize,
    fingers: usize,
}

/// What the pages name that no row holds and the rows that no page names, with
/// how much the walks found.
fn prose_problems(pages: &[(String, String)], rows: &[Row]) -> (Vec<String>, Found) {
    let table = Rows::new(rows);
    let combos = walk_pages(pages);
    let (gestures, mut problems, fingers) = walk_words(pages, &covering(rows));
    let found = Found {
        combos: combos.iter().filter(|m| m.bindings.is_some()).count(),
        gestures: gestures.len(),
        fingers,
    };
    let mentions: Vec<Mention> = combos.into_iter().chain(gestures).collect();
    let config = defaults(Super);
    for Mention {
        at,
        text,
        context,
        bindings,
    } in &mentions
    {
        let bindings = match bindings {
            Some(Ok(bindings)) => bindings,
            Some(Err(e)) => {
                problems.push(format!(
                    "{at}: {text}: the test cannot read it ({e}): correct the page"
                ));
                continue;
            }
            None if !rows
                .iter()
                .any(|r| !matches!(r.reads, Walk | Words(_)) && text.starts_with(r.label)) =>
            {
                let start: Vec<&str> = text.split_whitespace().take(6).collect();
                problems.push(format!(
                    "{at}: '{}' names no trigger the test reads after ` + `. Write one of: drag; \
                     left, right or middle with button, click or drag; wheel; scroll; arrow; up, \
                     down, left or right for those arrows; {}. Or pin the phrase in a row of \
                     tests/docs_keys_test.rs",
                    start.join(" "),
                    GESTURE_FORMS.as_str(),
                ));
                continue;
            }
            None => continue,
        };
        let named: Vec<String> = bindings.iter().map(Binding::to_string).collect();
        let named = named.join(", ");
        match table.holder(bindings, *context) {
            Ok(_) => {}
            Err(Unheld::NoRow(unknown)) => {
                let given: Vec<String> = unknown
                    .iter()
                    .map(|&b| {
                        let b = &bindings[b];
                        format!("{b} gives {}", defaults_of(b, &config))
                    })
                    .collect();
                problems.push(format!(
                    "{at}: {text} has no row ({}): add a row to tests/docs_keys_test.rs with the \
                     action the page means, or correct the page",
                    given.join("; ")
                ));
            }
            Err(Unheld::Apart(holding)) => {
                let labels: Vec<&str> = holding.iter().map(|&row| rows[row].label).collect();
                problems.push(format!(
                    "{at}: {text} names bindings of more than one row ({}): name each apart, or \
                     correct the page",
                    labels.join(", ")
                ));
            }
            Err(Unheld::Elsewhere(naming)) => {
                let covered: Vec<BindingContext> =
                    naming.iter().flat_map(|&row| table.coverage(row)).collect();
                problems.push(format!(
                    "{at}: {text}: no row holds {named} {}, only rows for {}: correct the page, or \
                     add a row to tests/docs_keys_test.rs with the action the page means",
                    context.map_or("", place),
                    places(&covered),
                ));
            }
            Err(Unheld::Unplaced(holding)) => {
                let contexts: Vec<BindingContext> =
                    holding.iter().map(|&row| rows[row].context).collect();
                problems.push(format!(
                    "{at}: {text}: rows for {} hold {named}: say on the page where it starts",
                    places(&contexts),
                ));
            }
        }
    }
    for (row, this) in rows.iter().enumerate() {
        if let Err(e) = &table.names[row] {
            problems.push(format!(
                "{}: the test cannot read the row ({e}): correct it in tests/docs_keys_test.rs",
                title(this)
            ));
            continue;
        }
        if !table.named_at(row, &mentions, pages).is_empty() {
            continue;
        }
        problems.push(match this.reads {
            Walk | Words(_) => format!(
                "{}: no page names it any more: drop the row from tests/docs_keys_test.rs",
                title(this)
            ),
            _ => format!(
                "'{}' is on no page any more: re-pin the row in tests/docs_keys_test.rs to the \
                 words the page says it with now",
                this.label
            ),
        });
    }
    for (phrase, _) in NOT_BINDINGS {
        if pages
            .iter()
            .all(|(_, text)| phrase_ranges(text, phrase).is_empty())
        {
            problems.push(format!(
                "'{phrase}' is on no page any more: drop it from NOT_BINDINGS in \
                 tests/docs_keys_test.rs"
            ));
        }
    }
    (problems, found)
}

/// The rows whose action the default bindings do not give, with where the pages
/// name each.
fn action_problems(pages: &[(String, String)], rows: &[Row]) -> Vec<String> {
    let table = Rows::new(rows);
    let mut mentions = walk_pages(pages);
    mentions.extend(walk_words(pages, &covering(rows)).0);
    let mut problems = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if let Err(problem) = check(row, &table.coverage(i), &defaults(row.mod_key)) {
            let at = table.named_at(i, &mentions, pages);
            problems.push(format!(
                "{}: {}, Mod is {:?}: {problem}: correct the page, or the row if the page is right",
                if at.is_empty() {
                    "on no page".to_string()
                } else {
                    at.join(", ")
                },
                title(row),
                row.mod_key,
            ));
        }
    }
    problems
}

#[test]
fn every_binding_in_the_prose_has_a_row_and_every_row_a_page() {
    let (problems, found) = prose_problems(&pages(), &rows());
    assert!(
        found.combos >= 111,
        "only {} combos found on the pages: is the walk broken?",
        found.combos
    );
    assert!(
        found.gestures >= 28,
        "only {} gestures in words found on the pages: is the walk broken?",
        found.gestures
    );
    assert!(
        found.fingers >= 40,
        "only {} counts of fingers found on the pages: is the walk broken?",
        found.fingers
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn every_row_gives_its_action_in_the_default_bindings() {
    let rows = rows();
    let problems = action_problems(&pages(), &rows);
    assert!(
        rows.len() >= 54,
        "only {} rows: was the table cut?",
        rows.len()
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

const SHEET: &str = "extras/shortcuts.svg";
const EXTRAS_CONFIG: &str = "extras/config.toml";
/// The title of the sheet's window, in its window rule and its autostart line.
const SHEET_TITLE: &str = "driftwm-shortcuts";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Column {
    Key,
    FourFingers,
}

/// What the words of the sheet mean, in the column they are for, as the config
/// spells the action. A row is used by the cell whose bindings give its action;
/// when a cell gives another, correct the sheet or `extras/config.toml`, and
/// drop a row that no cell uses.
const SHEET_WORDS: &[(Column, &str, &str)] = &[
    (Column::Key, "terminal", "exec-terminal"),
    (
        Column::Key,
        "find windows and apps",
        "exec ~/.config/driftwm/scripts/spotlight.sh",
    ),
    (Column::Key, "close the window", "close-window"),
    (
        Column::Key,
        "lock the screen",
        "spawn ~/.config/driftwm/scripts/lock.sh",
    ),
    (Column::Key, "log out", "quit"),
    (Column::Key, "move", "move-window"),
    (Column::Key, "move", "move-to-snap <dir>"),
    (Column::Key, "resize", "resize-window-snapped"),
    (Column::Key, "resize", "resize-to-snap <dir>"),
    (Column::Key, "maximize", "maximize-window-snapped"),
    (Column::Key, "fullscreen", "toggle-fullscreen"),
    (Column::Key, "nearest window", "focus-nearest <dir>"),
    (Column::FourFingers, "nearest window", "focus-nearest"),
    (Column::Key, "all windows", "zoom-to-fit"),
    (Column::FourFingers, "all windows", "zoom-to-fit"),
    (Column::Key, "home / back", "home-toggle"),
    (Column::FourFingers, "home / back", "home-toggle"),
    // Both center a window: the key the focused one, the hold the one under
    // the pointer.
    (Column::Key, "center the window", "center-window"),
    (Column::FourFingers, "center the window", "focus-center"),
    (Column::Key, "next window", "cycle-windows forward"),
    (Column::Key, "bookmark", "go-to-bookmark <n>"),
    (Column::Key, "save a bookmark", "set-bookmark <n>"),
    (
        Column::Key,
        "control center",
        "spawn flotsam toggleControlCenter",
    ),
    (
        Column::Key,
        "notifications",
        "spawn flotsam toggleNotificationCenter",
    ),
    (Column::Key, "clipboard", "spawn flotsam toggleClipboard"),
];

/// The rows of the sheet that tell bindings in words: the key cell, the words
/// cell, and each binding with where it starts and the action it gives there.
/// When one fails, correct the sheet or `extras/config.toml`; when the sheet
/// drops a row, drop it here.
fn sheet_pins() -> Vec<(&'static str, &'static str, Vec<Row>)> {
    let mouse = |text: &'static str, context, action: &'static str| {
        row("", Mouse(text), context, Super, action)
    };
    let gesture = |text: &'static str, context, action: &'static str| {
        row("", Gesture(text), context, Super, action)
    };
    vec![
        (
            "Two fingers, drag",
            "pan, on empty canvas",
            vec![
                mouse("trackpad-scroll", OnCanvas, "pan-viewport"),
                mouse("left", OnCanvas, "pan-viewport"),
            ],
        ),
        (
            "Pinch, wheel",
            "zoom, on empty canvas",
            vec![
                gesture("2-finger-pinch", OnCanvas, "zoom"),
                mouse("wheel-scroll", OnCanvas, "zoom"),
            ],
        ),
        (
            "Hold Super",
            "the same over windows",
            vec![
                mouse("super+trackpad-scroll", OnWindow, "pan-viewport"),
                mouse("super+left", OnWindow, "pan-viewport"),
                gesture("super+2-finger-pinch", OnWindow, "zoom"),
                mouse("super+wheel-scroll", OnWindow, "zoom"),
            ],
        ),
        (
            "Three fingers",
            "pan or zoom, anywhere",
            vec![
                gesture("3-finger-swipe", Anywhere, "pan-viewport"),
                gesture("3-finger-pinch", Anywhere, "zoom"),
            ],
        ),
        // flotsam's own click, no binding of driftwm.
        ("Click the island", "control center", vec![]),
    ]
}

enum SheetShape<'a> {
    Heading(&'a str),
    /// A key cell, then a words cell.
    Row(&'a str, &'a str),
    /// A cell under a heading of a count of fingers, on the line of its row.
    Cell(&'a str),
}

struct SheetText<'a> {
    line: usize,
    x: f64,
    y: f64,
    shape: SheetShape<'a>,
}

fn attributes(tag: &str) -> BTreeMap<&str, &str> {
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?<name>[\w-]+)\s*=\s*(?:"(?<double>[^"]*)"|'(?<single>[^']*)')"#).unwrap()
    });
    ATTRIBUTE
        .captures_iter(tag)
        .map(|attribute| {
            let value = attribute.name("double").or(attribute.name("single"));
            (
                attribute.name("name").unwrap().as_str(),
                value.unwrap().as_str(),
            )
        })
        .collect()
}

/// The `<text>` elements of the sheet but its title and notes that are no
/// rows, and the problems of those the test cannot read.
fn sheet_texts(svg: &str) -> (Vec<SheetText<'_>>, Vec<String>) {
    static TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)<text\b(?<attributes>[^>]*)>(?<body>.*?)</text>").unwrap()
    });
    static ROW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^\s*<tspan\b(?<key_attributes>[^>]*)>(?<key>[^<]*)</tspan>\s*",
            r"<tspan\b(?<what_attributes>[^>]*)>(?<what>[^<]*)</tspan>\s*$",
        ))
        .unwrap()
    });
    // The test reads each text at its own x and y, so an element around one or a
    // comment could hide or move it and pass as drawn. Renderers also disagree
    // on a tspan's dx, so a row built of dx spans can run out of the picture.
    static ELEMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<(?<name>[A-Za-z][\w:.-]*)").unwrap());
    static MOVED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<!--|\s(?<by>dx|dy)\s*=").unwrap());
    let mut problems: Vec<String> = MOVED
        .captures_iter(svg)
        .map(|moved| {
            format!(
                "{SHEET}: line {} has `{}`: give each text its own x and y, with no comment, dx \
                 or dy",
                line_of(svg, moved.get(0).unwrap().start()),
                moved.name("by").map_or("<!--", |by| by.as_str()),
            )
        })
        .collect();
    for (i, element) in ELEMENT.captures_iter(svg).enumerate() {
        let name = &element["name"];
        if !(i == 0 && name == "svg" || matches!(name, "style" | "rect" | "text" | "tspan")) {
            problems.push(format!(
                "{SHEET}: line {} has a <{name}>: write only <style>, <rect>, <text> and <tspan> \
                 in the <svg>",
                line_of(svg, element.get(0).unwrap().start()),
            ));
        }
    }
    let mut texts = Vec::new();
    for text in TEXT.captures_iter(svg) {
        let line = line_of(svg, text.get(0).unwrap().start());
        let body = text.name("body").unwrap().as_str();
        if body.contains('&') {
            problems.push(format!(
                "{SHEET}: line {line}: '{body}' has an entity: write the words without one"
            ));
            continue;
        }
        let tag = attributes(&text["attributes"]);
        let class = tag.get("class").copied();
        if matches!(class, Some("title" | "note")) && !ROW.is_match(body) {
            continue;
        }
        let plain = !body.contains('<');
        let names: Vec<&str> = tag.keys().copied().collect();
        let shape = match (names.as_slice(), class, tag.get("text-anchor")) {
            (["class", "x", "y"] | ["class", "text-anchor", "x", "y"], Some("head"), _)
                if plain =>
            {
                Some(SheetShape::Heading(body.trim()))
            }
            (["class", "text-anchor", "x", "y"], Some("key"), Some(&"end")) if plain => {
                Some(SheetShape::Cell(body))
            }
            (["x", "y"], ..) => ROW
                .captures(body)
                .filter(|row| {
                    let what = attributes(&row["what_attributes"]);
                    attributes(&row["key_attributes"]) == BTreeMap::from([("class", "key")])
                        && what.get("class") == Some(&"what")
                        && what.keys().copied().eq(["class", "x"])
                })
                .map(|row| {
                    SheetShape::Row(
                        row.name("key").unwrap().as_str().trim(),
                        row.name("what").unwrap().as_str().trim(),
                    )
                }),
            _ => None,
        };
        let at = |name: &str| -> Option<f64> { tag.get(name)?.parse().ok() };
        match (shape, at("x"), at("y")) {
            (Some(shape), Some(x), Some(y)) => texts.push(SheetText { line, x, y, shape }),
            _ => problems.push(format!(
                "{SHEET}: line {line}: '{}' is no text the test reads: write a heading (class \
                 \"head\"), a row (a tspan of class \"key\", then one of class \"what\" with its \
                 own x) or a cell (class \"key\", text-anchor \"end\")",
                collapsed(text.get(0).unwrap().as_str()),
            )),
        }
    }
    (texts, problems)
}

/// A key cell of the sheet as the pages write a combo, so it reads as theirs
/// do: `Super+1-4` is `Super+1` to `Super+4`, `Super+arrows` is
/// `Super+arrow`, `Alt+right-drag` is `Alt` + right drag.
fn page_combo(cell: &str) -> String {
    static CELL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?<mods>.+)\+(?:(?<low>\d+)-(?<high>\d+)|(?<arrows>arrows)",
            r"|(?:(?<button>left|right|middle)-)?drag)$",
        ))
        .unwrap()
    });
    let Some(parts) = CELL.captures(cell) else {
        return format!("`{cell}`");
    };
    let mods = &parts["mods"];
    if let (Some(low), Some(high)) = (parts.name("low"), parts.name("high")) {
        format!("`{mods}+{}` to `{mods}+{}`", low.as_str(), high.as_str())
    } else if parts.name("arrows").is_some() {
        format!("`{mods}+arrow`")
    } else {
        let button = parts
            .name("button")
            .map_or(String::new(), |button| format!("{} ", button.as_str()));
        format!("`{mods}` + {button}drag")
    }
}

/// Whether `bindings`, read from `cell` at `line`, give in `contexts` the action
/// of a row of `SHEET_WORDS` with the cell's `words` in `column`; marks that row
/// used.
fn sheet_meaning(
    (line, column, cell, words): (usize, Column, &str, &str),
    bindings: &Bindings,
    contexts: &[BindingContext],
    config: &Config,
    used: &mut [bool],
) -> Result<(), String> {
    let meant: Vec<usize> = (0..SHEET_WORDS.len())
        .filter(|&i| SHEET_WORDS[i].0 == column && SHEET_WORDS[i].1 == words)
        .collect();
    if meant.is_empty() {
        return Err(format!(
            "{SHEET}: line {line}: {cell} ({words}): no row of SHEET_WORDS in \
             tests/docs_keys_test.rs means these words in the {column:?} column: add one with \
             the action the sheet means, or correct the sheet"
        ));
    }
    let mut wrong = Vec::new();
    for i in meant {
        match gives(bindings, SHEET_WORDS[i].2, contexts, config) {
            Ok(()) => {
                used[i] = true;
                return Ok(());
            }
            Err(e) => wrong.push(e),
        }
    }
    Err(format!(
        "{SHEET}: line {line}: {cell} ({words}): {}: correct the sheet, or {EXTRAS_CONFIG}",
        wrong.join("; or ")
    ))
}

struct SheetFound {
    keys: usize,
    cells: usize,
    pins: usize,
}

/// What the sheet of shortcuts states that the bindings of `config_toml` over
/// the defaults do not give, with how much it read.
fn sheet_problems(svg: &str, config_toml: &str) -> (Vec<String>, SheetFound) {
    static VIEW_BOX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bviewBox="0 0 (?<w>\d+) (?<h>\d+)""#).unwrap());
    static FINGERS_HEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)^(?<count>{})\s+fingers$", NUMBER.as_str())).unwrap()
    });
    let (config, _) =
        Config::from_toml_collect(config_toml).unwrap_or_else(|e| panic!("{EXTRAS_CONFIG}: {e}"));
    assert!(
        config.mod_key == Super,
        "{EXTRAS_CONFIG} sets mod_key: every Super on {SHEET} is then wrong"
    );
    let (texts, mut problems) = sheet_texts(svg);

    let sheet_size: Option<(i32, i32)> = VIEW_BOX
        .captures(svg)
        .map(|size| (size["w"].parse().unwrap(), size["h"].parse().unwrap()));
    let window_size = config
        .window_rules
        .iter()
        .find(|rule| rule.title.as_ref().is_some_and(|t| t.matches(SHEET_TITLE)))
        .and_then(|rule| rule.size);
    if sheet_size.is_none() || sheet_size != window_size {
        let show = |size: Option<(i32, i32)>| {
            size.map_or("no size".to_string(), |(w, h)| format!("{w}x{h}"))
        };
        problems.push(format!(
            "{SHEET} is {} by its viewBox, and the {SHEET_TITLE} window rule in \
             {EXTRAS_CONFIG} gives {}: change them together",
            show(sheet_size),
            show(window_size),
        ));
    }
    if !config
        .autostart
        .iter()
        .any(|command| command.contains(SHEET_TITLE))
    {
        problems.push(format!(
            "{EXTRAS_CONFIG} has no {SHEET_TITLE} line in autostart, which the note of {SHEET} \
             tells how to delete: add it back, or correct the note"
        ));
    }

    let heads: Vec<(&SheetText, &str)> = texts
        .iter()
        .filter_map(|text| match text.shape {
            SheetShape::Heading(head) => Some((text, head)),
            _ => None,
        })
        .collect();
    let mut found = SheetFound {
        keys: 0,
        cells: 0,
        pins: 0,
    };
    let mut used = vec![false; SHEET_WORDS.len()];
    let pins = sheet_pins();
    let mut pinned = vec![false; pins.len()];
    for text in &texts {
        let SheetShape::Row(key, words) = text.shape else {
            continue;
        };
        let line = text.line;
        if !heads
            .iter()
            .any(|(head, _)| head.x == text.x && head.y < text.y)
        {
            problems.push(format!(
                "{SHEET}: line {line}: the row '{key}' is under no heading: put it under one \
                 at its x"
            ));
            continue;
        }
        if let Some(i) = pins.iter().position(|(cell, ..)| *cell == key) {
            pinned[i] = true;
            let (_, pinned_words, rows) = &pins[i];
            if words != *pinned_words {
                problems.push(format!(
                    "{SHEET}: line {line}: '{key}' reads '{words}', not '{pinned_words}': \
                     correct the sheet, or re-pin the row in tests/docs_keys_test.rs with the \
                     bindings it tells"
                ));
                continue;
            }
            found.pins += 1;
            for row in rows {
                if let Err(e) = check(row, &named_contexts(Some(row.context)), &config) {
                    problems.push(format!(
                        "{SHEET}: line {line}: {key} ({words}): {e}: correct the sheet, or \
                         {EXTRAS_CONFIG}"
                    ));
                }
            }
            continue;
        }
        // Super on the sheet is the key itself: read as mod3, a `Mod+` cell
        // gives nothing.
        match bindings(&page_combo(key), ModKey::Mod3) {
            Err(e) => problems.push(format!(
                "{SHEET}: line {line}: the test cannot read the key cell '{key}' ({e}): write it \
                 as Super+Q, Super+arrows, Super+1-4 or Alt+drag, or pin the row in \
                 tests/docs_keys_test.rs"
            )),
            Ok(bindings) => {
                found.keys += 1;
                // A drag starts over a window.
                let context = if matches!(bindings.first(), Some((Binding::Mouse(_), _))) {
                    OnWindow
                } else {
                    Anywhere
                };
                let cell = (line, Column::Key, key, words);
                if let Err(e) = sheet_meaning(cell, &bindings, &[context], &config, &mut used) {
                    problems.push(e);
                }
            }
        }
    }

    for text in &texts {
        let SheetShape::Cell(cell) = text.shape else {
            continue;
        };
        let line = text.line;
        let Some(&(head, heading)) = heads
            .iter()
            .filter(|(head, _)| head.x == text.x && head.y < text.y)
            .max_by(|(a, _), (b, _)| a.y.total_cmp(&b.y))
            .filter(|(_, heading)| FINGERS_HEADING.is_match(heading))
        else {
            problems.push(format!(
                "{SHEET}: line {line}: the cell '{cell}' is under no heading of a count of \
                 fingers: put it under one at its x"
            ));
            continue;
        };
        let Some(rows_x) = heads
            .iter()
            .filter(|(other, other_heading)| {
                other.y == head.y && other.x < head.x && !FINGERS_HEADING.is_match(other_heading)
            })
            .map(|(other, _)| other.x)
            .max_by(f64::total_cmp)
        else {
            let problem = format!(
                "{SHEET}: line {}: {heading} has no heading left of it on its line, whose rows \
                 its cells go with",
                head.line
            );
            if !problems.contains(&problem) {
                problems.push(problem);
            }
            continue;
        };
        let Some(words) = texts.iter().find_map(|row| match row.shape {
            SheetShape::Row(_, words) if row.y == text.y && row.x == rows_x => Some(words),
            _ => None,
        }) else {
            problems.push(format!(
                "{SHEET}: line {line}: the cell '{cell}' has no row on its line: put it on the \
                 line of the row whose words it does"
            ));
            continue;
        };
        let count = number(&FINGERS_HEADING.captures(heading).unwrap()["count"]);
        let name = cell
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase();
        match gesture_binding(None, (count, name), Trackpad, Super) {
            Err(e) => problems.push(format!(
                "{SHEET}: line {line}: the test cannot read the cell '{cell}' ({e}): write \
                 swipe, pinch in, pinch out or hold"
            )),
            Ok(binding) => {
                found.cells += 1;
                let label = format!("{cell}, {heading}");
                // The sheet gives these gestures no place, so they hold in each.
                let cell = (line, Column::FourFingers, label.as_str(), words);
                if let Err(e) =
                    sheet_meaning(cell, &vec![(binding, None)], &CONTEXTS, &config, &mut used)
                {
                    problems.push(e);
                }
            }
        }
    }

    for (i, (column, words, action)) in SHEET_WORDS.iter().enumerate() {
        if !used[i] {
            problems.push(format!(
                "{SHEET}: no cell of the {column:?} column gives `{action}` for '{words}': drop \
                 the row from SHEET_WORDS in tests/docs_keys_test.rs, or correct the sheet"
            ));
        }
    }
    for (i, (key, words, _)) in pins.iter().enumerate() {
        if !pinned[i] {
            problems.push(format!(
                "{SHEET}: '{key}' ({words}) is on the sheet no more: drop the pin from \
                 tests/docs_keys_test.rs, or correct the sheet"
            ));
        }
    }
    (problems, found)
}

#[test]
fn the_sheet_of_shortcuts_gives_what_it_says() {
    let (problems, found) = sheet_problems(
        &read(&repo().join(SHEET)),
        &read(&repo().join(EXTRAS_CONFIG)),
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    assert!(
        found.keys >= 16,
        "only {} key cells read on {SHEET}: is the reader broken?",
        found.keys
    );
    assert!(
        found.cells >= 3,
        "only {} cells of a count of fingers read on {SHEET}: is the reader broken?",
        found.cells
    );
    assert!(
        found.pins >= 3,
        "only {} pinned rows read on {SHEET}: is the reader broken?",
        found.pins
    );
}

type Replaces = &'static [(&'static str, &'static str)];

/// An edit of today's sheet or config, as replaces of each match, and a piece
/// of the problem the check must give for it, once, or `None` when it must take
/// the edit. When a replace finds nothing, write it for today's file; when a row
/// fails otherwise, the check reads that edit wrong.
const SHEET_EDITS: &[(&str, &str, Replaces, Option<&str>)] = &[
    (
        "a row commented out",
        SHEET,
        &[
            (r#"<text x="36" y="364">"#, r#"<!-- <text x="36" y="364">"#),
            ("fullscreen</tspan></text>", "fullscreen</tspan></text> -->"),
        ],
        Some("line 26 has `<!--`"),
    ),
    (
        "a cell moved by a group's transform",
        SHEET,
        &[
            (
                r#"<text x="684" y="304""#,
                r#"<g transform="translate(0 20)"><text x="684" y="304""#,
            ),
            (">hold</text>", ">hold</text></g>"),
        ],
        Some("line 42 has a <g>"),
    ),
    (
        "a row in a hidden group",
        SHEET,
        &[
            (
                r#"<text x="36" y="364">"#,
                r#"<g style="display:none"><text x="36" y="364">"#,
            ),
            ("fullscreen</tspan></text>", "fullscreen</tspan></text></g>"),
        ],
        Some("line 26 has a <g>"),
    ),
    (
        "a row in defs",
        SHEET,
        &[
            (r#"<text x="36" y="364">"#, r#"<defs><text x="36" y="364">"#),
            (
                "fullscreen</tspan></text>",
                "fullscreen</tspan></text></defs>",
            ),
        ],
        Some("line 26 has a <defs>"),
    ),
    (
        "a cell in an svg of its own",
        SHEET,
        &[
            (
                r#"<text x="684" y="304""#,
                r#"<svg y="20"><text x="684" y="304""#,
            ),
            (">hold</text>", ">hold</text></svg>"),
        ],
        Some("line 42 has a <svg>"),
    ),
    (
        "a prolog, a DOCTYPE and CDATA",
        SHEET,
        &[
            (
                "<svg xmlns",
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE svg>\n<svg xmlns",
            ),
            ("<style>", "<style><![CDATA["),
            ("</style>", "]]></style>"),
        ],
        None,
    ),
    (
        "a transform in single quotes on a cell",
        SHEET,
        &[(
            r#"<text x="684" y="244""#,
            r#"<text transform='translate(0 20)' x="684" y="244""#,
        )],
        Some("line 36: '<text transform="),
    ),
    (
        "Mod for Super",
        SHEET,
        &[(">Super+Q<", ">Mod+Q<")],
        Some("Mod+Q (close the window): key mod3+q gives `none`"),
    ),
    (
        "super in small letters",
        SHEET,
        &[(">Super+Q<", ">super+q<")],
        None,
    ),
    (
        "WINDOWS on the line of GO TO and FOUR FINGERS",
        SHEET,
        &[(r#"<text x="36" y="240""#, r#"<text x="36" y="220""#)],
        None,
    ),
    (
        "a THREE FINGERS heading above FOUR FINGERS",
        SHEET,
        &[(
            "MOVE AROUND</text>",
            "MOVE AROUND</text>\n  \
             <text x=\"684\" y=\"100\" class=\"head\" text-anchor=\"end\">THREE FINGERS</text>",
        )],
        None,
    ),
    (
        "the hold zooms out over a window",
        EXTRAS_CONFIG,
        &[(
            "[keybindings]",
            "[gestures.on-window]\n\"4-finger-hold\" = \"zoom-to-fit\"\n\n[keybindings]",
        )],
        Some(
            "hold, FOUR FINGERS (center the window): gesture 4-finger-hold gives `zoom-to-fit` \
             over a window, not `focus-center`",
        ),
    ),
    (
        "the hold a line lower",
        SHEET,
        &[(r#"<text x="684" y="304""#, r#"<text x="684" y="324""#)],
        Some("line 42: hold, FOUR FINGERS (next window): no row of SHEET_WORDS"),
    ),
    (
        "other words for the island",
        SHEET,
        &[(
            r#"Click the island</tspan><tspan x="520" class="what">control center"#,
            r#"Click the island</tspan><tspan x="520" class="what">notifications"#,
        )],
        Some("'Click the island' reads 'notifications', not 'control center'"),
    ),
    (
        "dx",
        SHEET,
        &[(">Super+Return<", r#" dx="4">Super+Return<"#)],
        Some("line 15 has `dx`"),
    ),
    (
        "dx in single quotes",
        SHEET,
        &[(">Super+Q<", " dx='4'>Super+Q<")],
        Some("line 17 has `dx`"),
    ),
    (
        "dy with spaces",
        SHEET,
        &[(">Super+L<", r#" dy = "4">Super+L<"#)],
        Some("line 18 has `dy`"),
    ),
    (
        "a row hidden by a style in single quotes",
        SHEET,
        &[(
            r#"<text x="36" y="364">"#,
            r#"<text x="36" y="364" style='display:none'>"#,
        )],
        Some("line 26: '<text x=\"36\" y=\"364\" style='display:none'>"),
    ),
    (
        "attributes in single quotes",
        SHEET,
        &[(r#"<text x="36" y="364">"#, "<text x='36' y='364'>")],
        None,
    ),
    (
        "a row of class note",
        SHEET,
        &[(
            "fullscreen</tspan></text>",
            "fullscreen</tspan></text>\n  <text x=\"36\" y=\"384\" class=\"note\">\
             <tspan class=\"key\">Super+Z</tspan><tspan x=\"196\" class=\"what\">undo</tspan></text>",
        )],
        Some("line 27: '<text x=\"36\" y=\"384\" class=\"note\">"),
    ),
    (
        "a note with a key in it",
        SHEET,
        &[(
            "run driftwm msg bindings in",
            r#"run <tspan class="key">driftwm msg bindings</tspan> in"#,
        )],
        None,
    ),
    (
        "a title in two colours",
        SHEET,
        &[(
            r#"class="title">driftwm</text>"#,
            r##"class="title">drift<tspan fill="#8a8a8a">wm</tspan></text>"##,
        )],
        None,
    ),
    (
        "words on a line of their own",
        SHEET,
        &[(
            r#"class="what">close the window<"#,
            "class=\"what\">\n      close the window\n    <",
        )],
        None,
    ),
    (
        "a FIVE FINGERS heading between GO TO and FOUR FINGERS",
        SHEET,
        &[(
            "FOUR FINGERS</text>",
            "FOUR FINGERS</text>\n  \
             <text x=\"600\" y=\"220\" class=\"head\" text-anchor=\"end\">FIVE FINGERS</text>",
        )],
        None,
    ),
    (
        "GO TO off the line of FOUR FINGERS",
        SHEET,
        &[(r#"<text x="372" y="220""#, r#"<text x="372" y="216""#)],
        Some("line 34: FOUR FINGERS has no heading left of it on its line"),
    ),
    (
        "a row over three lines",
        SHEET,
        &[(
            "<tspan class=\"key\">Super+Q</tspan><tspan x=\"196\" class=\"what\">close the window\
             </tspan></text>",
            "\n    <tspan class=\"key\">Super+Q</tspan>\n    <tspan x=\"196\" \
             class=\"what\">close the window</tspan>\n  </text>",
        )],
        None,
    ),
    (
        "Super+K for Super+Q",
        SHEET,
        &[(">Super+Q<", ">Super+K<")],
        Some("Super+K (close the window): key super+k gives `none`"),
    ),
    (
        "pinch for hold",
        SHEET,
        &[(">hold<", ">pinch<")],
        Some("gesture 4-finger-pinch gives `none` anywhere, not `focus-center`"),
    ),
    (
        "the clipboard on mod+b",
        EXTRAS_CONFIG,
        &[(r#""mod+v""#, r#""mod+b""#)],
        Some("Super+V (clipboard): key super+v gives `none`"),
    ),
    (
        "another size of the sheet's window",
        EXTRAS_CONFIG,
        &[("size = [720, 520]", "size = [720, 500]")],
        Some("gives 720x500: change them together"),
    ),
    (
        "other words for three fingers",
        SHEET,
        &[("pan or zoom, anywhere", "pan or zoom, over windows")],
        Some("'Three fingers' reads 'pan or zoom, over windows', not 'pan or zoom, anywhere'"),
    ),
    (
        "three fingers zoom out over the empty canvas",
        EXTRAS_CONFIG,
        &[(
            "[keybindings]",
            "[gestures.on-canvas]\n\"3-finger-swipe\" = \"zoom-to-fit\"\n\n[keybindings]",
        )],
        Some("gesture 3-finger-swipe gives `zoom-to-fit` over the empty canvas"),
    ),
    (
        "no sheet in autostart",
        EXTRAS_CONFIG,
        &[("--title driftwm-shortcuts", "")],
        Some("has no driftwm-shortcuts line in autostart"),
    ),
    (
        "a heading after its cells",
        SHEET,
        &[
            (
                r#"<text x="684" y="220" class="head" text-anchor="end">FOUR FINGERS</text>"#,
                "",
            ),
            (
                "</svg>",
                r#"<text x="684" y="220" class="head" text-anchor="end">FOUR FINGERS</text></svg>"#,
            ),
        ],
        None,
    ),
    ("indented with tabs", SHEET, &[("\n  <", "\n\t<")], None),
    (
        "the left column 4 px right",
        SHEET,
        &[
            (r#"<text x="36""#, r#"<text x="40""#),
            (r#"x="196""#, r#"x="200""#),
        ],
        None,
    ),
    (
        "the FOUR FINGERS column 4 px left",
        SHEET,
        &[(r#"x="684""#, r#"x="680""#)],
        None,
    ),
    (
        "a new block",
        SHEET,
        &[(
            r#"<text x="372" y="424"><tspan class="key">Super+V</tspan><tspan x="520""#,
            "<text x=\"250\" y=\"400\" class=\"head\">PANELS</text>\n  \
             <text x=\"250\" y=\"424\"><tspan class=\"key\">Super+V</tspan><tspan x=\"400\"",
        )],
        None,
    ),
];

#[test]
fn the_sheet_check_reads_edits_as_drawn() {
    let wrong: Vec<String> = SHEET_EDITS
        .iter()
        .filter_map(|&(label, file, replaces, expected)| {
            let mut svg = read(&repo().join(SHEET));
            let mut toml = read(&repo().join(EXTRAS_CONFIG));
            let text = if file == SHEET { &mut svg } else { &mut toml };
            for (from, to) in replaces {
                assert!(text.contains(from), "{label}: no '{from}' in {file}");
                *text = text.replace(from, to);
            }
            let (problems, _) = sheet_problems(&svg, &toml);
            let right = match expected {
                Some(piece) => {
                    problems
                        .iter()
                        .filter(|problem| problem.contains(piece))
                        .count()
                        == 1
                }
                None => problems.is_empty(),
            };
            (!right).then(|| format!("{label}: wanted {expected:?}, got {problems:#?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The problems the check of the prose finds on a made-up page `test.md`:
/// those at a line of it, and those that say a phrase whose words it has is on
/// no page.
fn problems_on(markdown: &str) -> Vec<String> {
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let page = words(markdown);
    let has = |phrase: &str| {
        let phrase = words(phrase);
        page.windows(phrase.len()).any(|words| words == phrase)
    };
    prose_problems(&[prepare("test.md", markdown)], &rows())
        .0
        .into_iter()
        .filter(|problem| {
            problem.starts_with("test.md:")
                || problem
                    .strip_prefix('\'')
                    .and_then(|problem| problem.split_once("' is on no page"))
                    .is_some_and(|(phrase, _)| has(phrase))
        })
        .collect()
}

/// Each row is a label and a made-up page that must raise no problem; when one
/// does, fix the walk, or the row's page if the new problem is right.
#[test]
fn made_up_pages_that_pass() {
    let pages = [
        (
            "a touchscreen column",
            "| Action | Touchscreen |\n| --- | --- |\n| Move the view | swipe with 1 finger |\n",
        ),
        (
            "a device after the gesture",
            "Swipe with 2 fingers on the touchscreen over the empty canvas.\n",
        ),
        (
            "a device after the place",
            "Swipe with 2 fingers over the empty canvas on the touchscreen.\n",
        ),
        (
            "the nearest device word before",
            "On the trackpad, a pinch with 3 fingers zooms, and on a touchscreen a swipe with 1 \
             finger over the empty canvas pans.\n",
        ),
        (
            "a combo in a touchscreen section",
            "## Touchscreen\n\n`Alt` + 3-finger swipe resizes the window.\n",
        ),
        (
            "an opening place",
            "Over the empty canvas, a pinch with 2 fingers zooms.\n",
        ),
        (
            "an opening place after an opening device",
            "On the trackpad over the empty canvas, a scroll with 2 fingers moves the view and a \
             pinch with 2 fingers zooms.\n",
        ),
        (
            "a device and a colon before an opening place",
            "Gestures:\n\n- **On the trackpad:** over the empty canvas, a scroll with 2 fingers \
             moves the view and a pinch with 2 fingers zooms.\n",
        ),
        (
            "a device without on before an opening place",
            "Gestures:\n\n- **Trackpad:** over the empty canvas, a scroll with 2 fingers moves the \
             view and a pinch with 2 fingers zooms.\n",
        ),
        (
            "a place in the lead of a list item",
            "Gestures:\n\n- **Over the empty canvas:** a pinch with 2 fingers zooms.\n",
        ),
        (
            "a place after a comma",
            "A pinch with 2 fingers, over the empty canvas, zooms.\n",
        ),
        (
            "a place after a link target",
            "A [pinch with 2 fingers](navigation.md#zoom) over a window goes to the app.\n",
        ),
        (
            "a place right before the gesture",
            "Anywhere, a swipe with 3 fingers moves the view, and over a window, a pinch with 2 \
             fingers goes to the app.\n",
        ),
        (
            "a row of anywhere over a window",
            "A swipe with 4 fingers over a window goes to the next window.\n",
        ),
        (
            "or with, on the device of its sentence",
            "A pinch in with 4 fingers on a touchscreen, or with 5, shows all windows.\n",
        ),
        (
            "or with, in a touchscreen section",
            "## Touchscreen\n\nA pinch in with 4 fingers, or with 5, shows all windows.\n",
        ),
        (
            "or with, then a device after a comma",
            "A pinch in with 5 fingers, or with 4 fingers, on a touchscreen shows all windows.\n",
        ),
        (
            "or with, then a place after a comma",
            "A pinch with 2 fingers, or with 3 fingers, over the empty canvas zooms.\n",
        ),
        (
            "or with, then a device for both and a place for one",
            "A swipe with 1 finger over the empty canvas, or with 3 fingers anywhere, on a \
             touchscreen pans the view.\n",
        ),
        (
            "or N, then a device",
            "A pinch in with 4 fingers, or 5, on a touchscreen shows all windows.\n",
        ),
        (
            "or N with a device of its own",
            "A pinch in with 4 fingers on the trackpad, or 5 on a touchscreen, shows all windows.\n",
        ),
        (
            "or N with a place of its own",
            "A pinch with 3 fingers anywhere, or 2 over the empty canvas, zooms.\n",
        ),
        (
            "or and a number word that starts other words",
            "Swipe with 4 fingers, or one of the arrows with `Mod`, to go to the next window.\n",
        ),
        (
            "or and a number word before code",
            "Swipe with 4 fingers, or one `Mod` + arrow, to go to the next window.\n",
        ),
        (
            "a place before the gesture over the place of an or item",
            "Over the empty canvas, a pinch with 2 fingers, or with 3 fingers anywhere, zooms.\n",
        ),
        (
            "or with and a number after no gesture",
            "Set it to 2, or with 3 more.\n",
        ),
        (
            "a question ends a sentence",
            "No touchscreen? Rest 4 fingers to focus the window.\n",
        ),
        (
            "a semicolon ends a sentence",
            "The touchscreen has no hold; rest 4 fingers to focus the window.\n",
        ),
        (
            "a comparison before a gesture",
            "Like a swipe, a pinch with 3 fingers zooms.\n",
        ),
        (
            "each gesture with its count",
            "The 4-finger swipe, the 4-finger pinch in and the 4-finger pinch out have defaults.\n",
        ),
        (
            "bold around the count",
            "Swipe with **3 fingers** anywhere.\n",
        ),
        (
            "bold italics around the count",
            "A pinch with ***2 fingers*** over the empty canvas zooms.\n",
        ),
        (
            "italics around bold around the count",
            "Swipe with _**3 fingers**_ anywhere.\n",
        ),
        (
            "italics that close after a dot",
            "*Tip.* Over the empty canvas, a scroll with 2 fingers moves the view and a pinch with \
             2 fingers zooms.\n",
        ),
        (
            "a mark in a bare link",
            "See https://example.com/_x/3-finger-tap for more.\n",
        ),
        (
            "bold in a phrase of NOT_BINDINGS",
            "| Tap or double tap, **4 fingers** | none |\n",
        ),
        (
            "a count in a link target",
            "A [tap](keys.md#3-finger-tap) goes to the window.\n",
        ),
        (
            "a quote indented with spaces",
            "  > Swipe with\n  > 3 fingers anywhere.\n",
        ),
    ];
    let failed: Vec<String> = pages
        .iter()
        .filter_map(|(label, page)| {
            let problems = problems_on(page);
            (!problems.is_empty()).then(|| format!("{label}: {page:?}\n{}", problems.join("\n")))
        })
        .collect();
    assert!(failed.is_empty(), "\n{}", failed.join("\n\n"));
}

/// Each row is a label, a made-up page, the line of its problem and a phrase
/// that problem says; when one is missing, the walk lost a check. A swipe with
/// 1 finger is no trackpad gesture and a hold no touchscreen one, so a page
/// that names both devices fails through each.
#[test]
fn made_up_pages_that_fail() {
    let pages = [
        (
            "a hold on the touchscreen",
            "Rest 4 fingers on the touchscreen to focus the window.\n",
            1,
            "cannot read it",
        ),
        (
            "a hold in a touchscreen column",
            "| Action | Touchscreen |\n| --- | --- |\n| Focus | rest 4 fingers |\n",
            3,
            "cannot read it",
        ),
        (
            "both devices before, read on the trackpad",
            "Trackpad and touchscreen: swipe with 1 finger over the empty canvas.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices before, read on the touchscreen",
            "Trackpad and touchscreen: rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices after, read on the trackpad",
            "Swipe with 1 finger over the empty canvas on the trackpad and on a touchscreen.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices after, read on the touchscreen",
            "Rest 4 fingers on the trackpad and on a touchscreen.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices with articles and or",
            "Swipe with 1 finger over the empty canvas on a touchscreen or a trackpad.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices with articles, before",
            "On a touchscreen or a trackpad, rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices in the plural",
            "On touchscreens and trackpads, rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices with on and or",
            "Rest 4 fingers on the trackpad or on a touchscreen.\n",
            1,
            "cannot read it",
        ),
        (
            "both devices with one on",
            "Swipe with 1 finger over the empty canvas on the touchscreen and the trackpad.\n",
            1,
            "cannot read it",
        ),
        (
            "e.g. ends no sentence",
            "On a touchscreen, e.g. a tablet, rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "i.e. ends no sentence",
            "On a touchscreen, i.e. a tablet, rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "a semicolon in code ends no sentence",
            "On a touchscreen (`a; b`), rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "a dot in a link target ends no sentence",
            "On a touchscreen (see [Navigation](navigation.md)), rest 4 fingers.\n",
            1,
            "cannot read it",
        ),
        (
            "rows of several places",
            "A pinch with 2 fingers zooms.\n",
            1,
            "rows for over a window and over the empty canvas hold gesture 2-finger-pinch: say on \
             the page where it starts",
        ),
        (
            "anywhere without a row that covers every place",
            "A pinch with 2 fingers anywhere zooms.\n",
            1,
            "no row holds gesture 2-finger-pinch anywhere, only rows for over a window and over \
             the empty canvas",
        ),
        (
            "a place after other words",
            "A pinch with 2 fingers zooms anywhere.\n",
            1,
            "say on the page where it starts",
        ),
        (
            "a place in the middle of the sentence",
            "`Mod` + drag anywhere, and a pinch with 2 fingers zooms.\n",
            1,
            "say on the page where it starts",
        ),
        (
            "on the canvas without empty",
            "A pinch with 2 fingers on the canvas zooms.\n",
            1,
            "say on the page where it starts",
        ),
        (
            "or with goes on with the gesture before it",
            "A pinch in with 4 fingers, or with 5, shows all windows.\n",
            1,
            "gesture 5-finger-pinch-in",
        ),
        (
            "or N goes on with the gesture before it",
            "A pinch in with 4 fingers, or 5, shows all windows.\n",
            1,
            "gesture 5-finger-pinch-in",
        ),
        (
            "or N with a number word before a comma",
            "A pinch in with 4 fingers, or five, shows all windows.\n",
            1,
            "gesture 5-finger-pinch-in",
        ),
        (
            "anywhere before the gesture over the place of an or item",
            "Anywhere, a pinch with 2 fingers, or with 3 fingers over the empty canvas, zooms.\n",
            1,
            "no row holds gesture 2-finger-pinch anywhere",
        ),
        (
            "a device before the gesture over the device of an or item",
            "On the trackpad, swipe with 1 finger, or with 2 fingers on a touchscreen.\n",
            1,
            "cannot read it",
        ),
        (
            "or N with a number word before a device",
            "A pinch in with 4 fingers, or three on a touchscreen, shows all windows.\n",
            1,
            "touch 3-finger-pinch-in",
        ),
        (
            "or N with digits before other words",
            "Swipe with 3 fingers or 6 to move the view.\n",
            1,
            "got 6",
        ),
        (
            "a dot after a bare link ends the sentence",
            "## Touchscreen\n\nOn the trackpad it differs, see https://example.com/x. Rest 4 \
             fingers.\n",
            3,
            "cannot read it",
        ),
        (
            "or with fingers after no gesture",
            "Or with 3 fingers it pans.\n",
            1,
            "follows no gesture",
        ),
        (
            "a verb without its count",
            "A swipe or a pinch with 3 fingers moves the view.\n",
            1,
            "'A swipe or a pinch with 3 fingers': give each gesture its own count",
        ),
        (
            "verbs in a list without their counts",
            "A swipe, a pinch or a hold with 3 fingers moves the view.\n",
            1,
            "give each gesture its own count",
        ),
        (
            "a tap, then a swipe",
            "A tap, then a swipe with 3 fingers moves the window.\n",
            1,
            "give each gesture its own count",
        ),
        (
            "tap and then swipe",
            "Tap and then swipe with 3 fingers to move the window.\n",
            1,
            "give each gesture its own count",
        ),
        (
            "a count in code",
            "A swipe with `5` fingers moves the view.\n",
            1,
            "write the count outside code",
        ),
        (
            "a plural count before a hyphen",
            "A 3-fingers swipe moves the view.\n",
            1,
            "counts fingers in no gesture",
        ),
        (
            "a count in italics",
            "A swipe with _6 fingers_ moves the view.\n",
            1,
            "cannot read it",
        ),
    ];
    let passed: Vec<String> = pages
        .iter()
        .filter_map(|(label, page, line, why)| {
            let problems = problems_on(page);
            let at = format!("test.md:{line}:");
            (!problems
                .iter()
                .any(|problem| problem.starts_with(&at) && problem.contains(why)))
            .then(|| {
                format!(
                    "{label}: {page:?} has no problem at {at} that says {why:?}:\n{}",
                    problems.join("\n")
                )
            })
        })
        .collect();
    assert!(passed.is_empty(), "\n{}", passed.join("\n\n"));
}

/// A row the test cannot read is a problem of its own, and the walk still
/// reports the page's gesture that it was to hold.
#[test]
fn an_unreadable_row_is_a_problem_and_the_walk_goes_on() {
    let rows = [trackpad("rest 4 fingrs", Anywhere, "focus-center")];
    let pages = [prepare("test.md", "Rest 4 fingers to focus the window.\n")];
    let (problems, _) = prose_problems(&pages, &rows);
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("rest 4 fingrs (Trackpad, Anywhere): the test cannot read")),
        "{problems:#?}"
    );
    assert!(
        problems.iter().any(|p| p.starts_with("test.md:1:")),
        "{problems:#?}"
    );
    assert!(
        !problems.iter().any(|p| p.contains("no page names it")),
        "{problems:#?}"
    );
}

#[test]
fn the_action_check_reports_an_unreadable_row() {
    let rows = [trackpad("rest 4 fingrs", Anywhere, "focus-center")];
    let problems = action_problems(&[], &rows);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("rest 4 fingrs") && p.contains("the test cannot read it")),
        "{problems:#?}"
    );
}

/// A row of Anywhere speaks for over a window and over the empty canvas too,
/// unless another row states the exception there.
#[test]
fn a_row_of_anywhere_must_give_its_action_in_every_place_it_covers() {
    let alone = [trackpad("pinch with 2 fingers", Anywhere, "none")];
    let problems = action_problems(&[], &alone);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("gives `zoom` over the empty canvas, not `none`")),
        "{problems:#?}"
    );
    let with_exception = [
        trackpad("pinch with 2 fingers", Anywhere, "none"),
        trackpad("pinch with 2 fingers", OnCanvas, "zoom"),
    ];
    let problems = action_problems(&[], &with_exception);
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Each form the messages list, filled with a count, reads whole into the
/// trigger the config's parser gives on each device whose parser has it, and
/// some device has each form.
#[test]
fn every_listed_form_reads_as_the_config_trigger_on_each_device_that_has_it() {
    let hyphens = |name: &str| name.replace(' ', "-");
    let forms: Vec<(String, String)> = names_with()
        .iter()
        .map(|name| (format!("{name} with N fingers"), hyphens(name)))
        .chain(
            OTHER_FORMS
                .iter()
                .map(|(form, name)| (form.to_string(), name.to_string())),
        )
        .chain(
            after_count_names()
                .iter()
                .map(|name| (format!("N-finger {name}"), hyphens(name))),
        )
        .collect();
    for (form, name) in forms {
        let mut read = 0;
        for fingers in 1..=5 {
            let trigger = format!("{fingers}-finger-{name}");
            let on_trackpad = match name.as_str() {
                "scroll" => (fingers == 2)
                    .then(|| parse_mouse_binding("trackpad-scroll", Super).map(Binding::Mouse)),
                _ => Some(parse_gesture_binding(&trigger, Super).map(Binding::Gesture)),
            };
            let expected = [
                (Trackpad, on_trackpad.and_then(Result::ok)),
                (
                    Touchscreen,
                    parse_touch_trigger(&trigger).ok().map(Binding::Touch),
                ),
            ];
            for (device, binding) in expected {
                let Some(binding) = binding else { continue };
                let phrase = form.replace('N', &fingers.to_string());
                assert!(
                    words(&phrase, device, Super) == Ok(binding),
                    "'{phrase}' on the {device:?} is not read as `{trigger}`"
                );
                read += 1;
            }
        }
        assert!(read > 0, "no device's parser has '{form}'");
    }
}

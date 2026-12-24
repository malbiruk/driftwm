//! Numbers the pages quote inside a sentence, pinned to the constants of the
//! code, and a walk that finds every time (`30 seconds`, `50 ms`,
//! `10 times per second`) outside fences and generated blocks that no row
//! covers. Such a time needs a row or an [`UNSOURCED`] entry. A bare "a second"
//! is not a number: "a second window" is an ordinal.

use std::sync::LazyLock;

use regex::Regex;

use super::docs_common::{collapsed, prose, read, readme_and_docs, repo, without_generated};
use super::shader_docs::wallpaper_shaders;
use crate::grabs::MIN_SUSPENDED_SIZE;
use crate::ipc::{
    MAX_COMMAND_SIZE, MAX_CONNECTIONS, SCREEN_COORD_LIMIT, SIZE_LIMIT, WRITE_TIMEOUT,
};
use crate::render::{MAX_DIM, MAX_TILE, MAX_WHOLE_LOD_DIM, SHADER_COMPILE_ERROR, launching_label};
use crate::state::persistence::STATE_FILE_WRITE_INTERVAL;
use crate::state::{
    ARRIVAL_GRACE, AUTO_PLACE_CLUSTER_THRESHOLD, CAMERA_WRITE_DEBOUNCE, FALLBACK_WINDOW, MARK_TTL,
    MAX_BOOKMARK_NAME, MAX_BOOKMARKS, RELAUNCH_TTL, WRITE_DEBOUNCE, YOUNG_GRACE,
};
use driftwm::canvas::{CAMERA_LIMIT, POSITION_LIMIT, VIEW_VELOCITY_WINDOW, ZOOM_OUT_BEYOND_FIT};
use driftwm::config::Config;
use driftwm::output_scale::SCALE_STEP;
use driftwm::sharp_zoom::SHARP_ZOOM_CAP;

/// What a row compares: a number, or a piece of text.
#[derive(Debug, PartialEq)]
enum Value {
    Number(f64),
    Text(String),
}

impl From<f64> for Value {
    fn from(number: f64) -> Self {
        Value::Number(number)
    }
}

impl From<String> for Value {
    fn from(text: String) -> Self {
        Value::Text(text)
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Rounded, so float noise such as 40.00000000000001 never shows.
            Value::Number(n) => write!(f, "{}", (n * 1e9).round() / 1e9),
            Value::Text(text) => write!(f, "{text}"),
        }
    }
}

/// One phrase of one page, `times` occurrences, against a code value.
///
/// The code value has to equal `expected` (within `tolerance`, a fraction, for a
/// phrase that rounds it). The phrase has to write `expected`, so that editing
/// only `expected` cannot silence a row: as one of its digits, or as a word of
/// [`word_values`] (`five`, `half`, `a third`, `a second`), or, for text, as
/// itself.
struct Row {
    page: &'static str,
    phrase: &'static str,
    times: usize,
    code: Value,
    expected: Value,
    tolerance: f64,
}

impl Row {
    fn near(mut self, tolerance: f64) -> Self {
        self.tolerance = tolerance;
        self
    }
}

fn pin(
    page: &'static str,
    phrase: &'static str,
    code: impl Into<Value>,
    expected: impl Into<Value>,
) -> Row {
    Row {
        page,
        phrase,
        times: 1,
        code: code.into(),
        expected: expected.into(),
        tolerance: 0.0,
    }
}

fn secs(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64()
}

fn millis(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn wallpaper_count() -> f64 {
    wallpaper_shaders().len() as f64
}

fn rows() -> Vec<Row> {
    let defaults = Config::default();
    let ipc = "docs/ipc-protocol.md";
    let suspend = "docs/suspend.md";
    let session = "docs/session.md";
    let shaders = "docs/shaders.md";
    let gigapixel = "docs/gigapixel-wallpapers.md";
    vec![
        pin(
            ipc,
            "over 1 MiB",
            MAX_COMMAND_SIZE as f64 / (1 << 20) as f64,
            1.0,
        ),
        pin(ipc, "within a second", secs(WRITE_TIMEOUT), 1.0),
        pin(
            ipc,
            "up to 1024 connections",
            MAX_CONNECTIONS as f64,
            1024.0,
        ),
        pin(ipc, "1 to 32767", SIZE_LIMIT as f64, 32767.0),
        pin(ipc, "about ±9e15", CAMERA_LIMIT, 9e15),
        pin(ipc, "about ±9e15", POSITION_LIMIT as f64, 9e15).near(0.01),
        pin(
            ipc,
            "within ±2147483647",
            SCREEN_COORD_LIMIT as f64,
            2147483647.0,
        ),
        pin(
            ipc,
            "up to 16384 pixels on each side",
            MAX_DIM as f64,
            16384.0,
        ),
        pin(ipc, "Bookmarks: 256,", MAX_BOOKMARKS as f64, 256.0),
        pin(
            ipc,
            "names of up to 256 bytes",
            MAX_BOOKMARK_NAME as f64,
            256.0,
        ),
        pin(
            ipc,
            "up to about 10 times per second",
            1.0 / secs(STATE_FILE_WRITE_INTERVAL),
            10.0,
        ),
        pin(
            suspend,
            "closes within 30 seconds after it opened",
            secs(YOUNG_GRACE),
            30.0,
        ),
        pin(suspend, "has 10 seconds for it", secs(MARK_TTL), 10.0),
        pin(
            suspend,
            "works for 5 seconds after the start",
            secs(FALLBACK_WINDOW),
            5.0,
        ),
        pin(
            suspend,
            "or up to 30 seconds when",
            secs(RELAUNCH_TTL),
            30.0,
        ),
        pin(
            suspend,
            "name after about 30 seconds",
            secs(RELAUNCH_TTL),
            30.0,
        ),
        pin(
            suspend,
            "120 by 120 pixels",
            MIN_SUSPENDED_SIZE as f64,
            120.0,
        ),
        pin(
            suspend,
            "<app> launching…",
            launching_label("<app>"),
            "<app> launching…".to_string(),
        ),
        pin(
            "docs/ipc.md",
            "as small as 120 by 120",
            MIN_SUSPENDED_SIZE as f64,
            120.0,
        ),
        pin("docs/monitors.md", "in steps of 0.25", SCALE_STEP, 0.25),
        pin(
            session,
            "more than 30 seconds to show a window",
            secs(RELAUNCH_TTL),
            30.0,
        ),
        pin(
            session,
            "about a second after a window changes",
            secs(WRITE_DEBOUNCE),
            1.0,
        ),
        pin(
            session,
            "at most the last second of changes",
            secs(WRITE_DEBOUNCE),
            1.0,
        ),
        pin(
            session,
            "five seconds after the view moves",
            secs(CAMERA_WRITE_DEBOUNCE),
            5.0,
        ),
        pin(
            session,
            "the last five seconds of moving around",
            secs(CAMERA_WRITE_DEBOUNCE),
            5.0,
        ),
        pin(
            shaders,
            "average over the last 50 ms",
            millis(VIEW_VELOCITY_WINDOW),
            50.0,
        ),
        pin(
            shaders,
            "zero within 50 ms after it ends",
            millis(VIEW_VELOCITY_WINDOW),
            50.0,
        ),
        pin(
            shaders,
            "background shader: compile error: …",
            format!("{SHADER_COMPILE_ERROR}…"),
            "background shader: compile error: …".to_string(),
        ),
        pin(
            shaders,
            "Over 4096 pixels it does so in tiles",
            MAX_TILE as f64,
            4096.0,
        ),
        pin(
            "docs/canvas.md",
            "Up to 200%, apps that can draw",
            SHARP_ZOOM_CAP * 100.0,
            200.0,
        ),
        pin(
            "docs/canvas.md",
            "zooms between 100% and",
            defaults.zoom_max * 100.0,
            100.0,
        ),
        pin(
            "docs/canvas.md",
            "and half the zoom that shows every window",
            ZOOM_OUT_BEYOND_FIT,
            0.5,
        ),
        pin(
            "docs/getting-started.md",
            "100% is the closest zoom",
            defaults.zoom_max * 100.0,
            100.0,
        ),
        pin(
            "docs/windows.md",
            "For 10 seconds after a window opened",
            secs(ARRIVAL_GRACE),
            10.0,
        ),
        pin(
            "docs/windows.md",
            "less than a third of the focused window",
            AUTO_PLACE_CLUSTER_THRESHOLD,
            0.33,
        ),
        pin(
            "docs/background.md",
            "comes with ten besides the dot grid",
            wallpaper_count(),
            10.0,
        ),
        pin(
            gigapixel,
            "at most 16384 pixels on the longer side",
            MAX_WHOLE_LOD_DIM as f64,
            16384.0,
        ),
        pin(
            gigapixel,
            "128 MB by default",
            defaults.background.cache_budget_mb as f64,
            128.0,
        ),
        pin(
            "docs/navigation.md",
            "Below 50% zoom the mouse",
            defaults.zoom_interact_min * 100.0,
            50.0,
        ),
        pin(
            "docs/navigation.md",
            "From 50% on, a click",
            defaults.zoom_interact_min * 100.0,
            50.0,
        ),
        pin(
            "docs/navigation.md",
            "100% is the closest",
            defaults.zoom_max * 100.0,
            100.0,
        ),
        pin(
            "docs/rules-input.md",
            "50% zoom by default",
            defaults.zoom_interact_min * 100.0,
            50.0,
        ),
    ]
}

/// Times on a page that nothing in the code gives: `(page, phrase, why)`. The
/// phrase has to be on the page, so a stale entry fails. Empty today: every time
/// on the pages has a source.
const UNSOURCED: &[(&str, &str, &str)] = &[];

/// A number in digits or a word, and the unit after it.
const NUMBER: &str = r"(?:\d[\d.,]*|(?:one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|fifteen|twenty|thirty|forty|fifty|sixty|ninety|hundred|half an?)\b)";

/// A time: a number or a range, `5 to 30 seconds`, a unit after it, with a
/// space or a hyphen between (`a 30-second wait`); a rate, `10 times per
/// second` or `3 times a second`; or a frequency in Hz.
static TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b{n}(?:\s*(?:to|or|-)\s*{n})?[\s-]*(?:ms|milliseconds?|s|secs?|seconds?|mins?|minutes?|hrs?|hours?)\b|\b{n}\s+(?:\w+\s+){{0,3}}(?:per\s+second|times\s+a\s+second)\b|\b\d+(?:\.\d+)?\s*Hz\b",
        n = NUMBER
    ))
    .unwrap()
});

/// The numbers a phrase writes in digits, thousands separators read.
fn digits_in(phrase: &str) -> Vec<f64> {
    static DIGITS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d{1,3}(?:,\d{3})+|\d[\d.]*(?:e\d+)?").unwrap());
    DIGITS
        .find_iter(phrase)
        .filter_map(|m| {
            m.as_str()
                .replace(',', "")
                .trim_end_matches('.')
                .parse()
                .ok()
        })
        .collect()
}

/// What the number words of a phrase mean. "a third" is the 0.33 the code has.
fn word_values(phrase: &str) -> Vec<f64> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|fifteen|twenty|thirty|forty|fifty|sixty|ninety|hundred|half|third|a second|last second)\b",
        )
        .unwrap()
    });
    const MEANINGS: [(&str, f64); 22] = [
        ("one", 1.0),
        ("two", 2.0),
        ("three", 3.0),
        ("four", 4.0),
        ("five", 5.0),
        ("six", 6.0),
        ("seven", 7.0),
        ("eight", 8.0),
        ("nine", 9.0),
        ("ten", 10.0),
        ("eleven", 11.0),
        ("twelve", 12.0),
        ("fifteen", 15.0),
        ("twenty", 20.0),
        ("thirty", 30.0),
        ("forty", 40.0),
        ("fifty", 50.0),
        ("sixty", 60.0),
        ("ninety", 90.0),
        ("hundred", 100.0),
        ("half", 0.5),
        ("third", 0.33),
    ];
    WORDS
        .find_iter(phrase)
        .map(|m| m.as_str().to_lowercase())
        .filter_map(|word| match word.as_str() {
            "a second" | "last second" => Some(1.0),
            word => MEANINGS.iter().find(|(w, _)| *w == word).map(|(_, v)| *v),
        })
        .collect()
}

/// Whether the phrase writes the value the row expects: as digits, as a number
/// word, or for text as itself.
fn phrase_writes(phrase: &str, expected: &Value) -> bool {
    match expected {
        Value::Text(text) => phrase.contains(text.as_str()),
        Value::Number(n) => {
            let mut written = digits_in(phrase);
            written.extend(word_values(phrase));
            written.iter().any(|w| same(*w, *n, 0.0))
        }
    }
}

fn same(code: f64, expected: f64, tolerance: f64) -> bool {
    (code - expected).abs() <= (tolerance * expected.abs()).max(1e-9 * expected.abs().max(1.0))
}

/// `README.md` and every page of `docs/` as the path the rows use, with its
/// text without generated blocks and whitespace collapsed; `outside_fences`
/// also drops fenced code.
fn pages(outside_fences: bool) -> Vec<(String, String)> {
    readme_and_docs()
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(repo())
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let markdown = without_generated(&read(&path));
            let text = if outside_fences {
                collapsed(&prose(&markdown))
            } else {
                collapsed(&markdown)
            };
            (name, text)
        })
        .collect()
}

#[test]
fn numbers_in_the_pages_match_the_code() {
    let pages = pages(false);
    let rows = rows();
    let mut problems = Vec::new();
    for row in &rows {
        let Some((_, text)) = pages.iter().find(|(name, _)| name == row.page) else {
            problems.push(format!("{} does not exist: update the row", row.page));
            continue;
        };
        let (page, phrase) = (row.page, row.phrase);
        let agrees = match (&row.code, &row.expected) {
            (Value::Number(code), Value::Number(expected)) => same(*code, *expected, row.tolerance),
            (code, expected) => code == expected,
        };
        if !agrees {
            problems.push(format!(
                "the code now says {}: update the phrase on {page} ('{phrase}' was written for {}), \
                 then the row in src/tests/docs_numbers.rs",
                row.code, row.expected
            ));
        }
        if !phrase_writes(phrase, &row.expected) {
            problems.push(format!(
                "the row for '{phrase}' on {page} expects {}, which the phrase does not write: \
                 the phrase and the row must say the same value",
                row.expected
            ));
        }
        let found = text.matches(phrase).count();
        if found < row.times {
            problems.push(format!(
                "{page} no longer says '{phrase}' ({} times expected, {found} found): put the \
                 number back, or update the row",
                row.times
            ));
        } else if found > row.times {
            problems.push(format!(
                "{page} says '{phrase}' {found} times, the row expects {}: lengthen the phrase \
                 or update the count",
                row.times
            ));
        }
    }
    assert!(
        rows.len() >= 30,
        "only {} rows: was the table cut?",
        rows.len()
    );
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn every_time_on_a_page_has_a_row() {
    let rows = rows();
    let mut found = 0;
    let mut problems = Vec::new();
    for (page, text) in pages(true) {
        for (entry_page, phrase, _) in UNSOURCED {
            if *entry_page == page && !text.contains(phrase) {
                problems.push(format!(
                    "UNSOURCED names '{phrase}' on {page}, which is not there any more: drop it"
                ));
            }
        }
        let phrases = rows
            .iter()
            .filter(|row| row.page == page)
            .map(|row| row.phrase)
            .chain(
                UNSOURCED
                    .iter()
                    .filter(|(entry_page, ..)| *entry_page == page)
                    .map(|(_, phrase, _)| *phrase),
            );
        let covered: Vec<std::ops::Range<usize>> = phrases
            .flat_map(|phrase| {
                text.match_indices(phrase)
                    .map(move |(at, _)| at..at + phrase.len())
            })
            .collect();
        for time in TIME.find_iter(&text) {
            found += 1;
            if !covered
                .iter()
                .any(|span| span.start <= time.start() && time.end() <= span.end)
            {
                problems.push(format!(
                    "{page} says '{}' and no row of src/tests/docs_numbers.rs covers it: add a row \
                     with the constant it comes from, or add it to UNSOURCED with the reason",
                    time.as_str()
                ));
            }
        }
    }
    assert!(found >= 8, "only {found} times found: is the walk broken?");
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn the_walk_reads_rates_and_skips_ordinals() {
    for ordinal in [
        "one window and a second one",
        "a 4 finger swipe a second time",
        "A second window opens",
    ] {
        assert!(!TIME.is_match(ordinal), "{ordinal}");
    }
    for time in [
        "10 times per second",
        "10 times a second",
        "half a second",
        "a 30-second wait",
        "50 milliseconds",
        "5 to 30 seconds",
        "60 Hz",
    ] {
        assert!(TIME.is_match(time), "{time}");
    }
}

#[test]
fn digits_read_thousands_separators() {
    assert_eq!(
        digits_in("16,384 pixels, 1,000 ms, 9e15, 0.25"),
        [16384.0, 1000.0, 9e15, 0.25]
    );
}

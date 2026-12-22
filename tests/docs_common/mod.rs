//! What the tests that read the README and the pages of `docs/` share.
#![allow(dead_code)] // every test crate uses a part

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

/// `names!(Type { Pattern => "name", ... })` gives the docs' names for a type's
/// variants and a function from a value to its name. Both come from one `match`,
/// so a new variant does not compile until it is named.
#[allow(unused_macros)] // every test crate uses a part
macro_rules! names {
    ($ty:ty { $($pattern:pat => $name:literal),+ $(,)? }) => {{
        fn of(value: &$ty) -> &'static str {
            match value {
                $($pattern => $name),+
            }
        }
        (vec![$($name),+], of as fn(&$ty) -> &'static str)
    }};
}
#[allow(unused_imports)]
pub(crate) use names;

pub fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

pub fn docs_pages() -> Vec<PathBuf> {
    let mut pages: Vec<PathBuf> = std::fs::read_dir(repo().join("docs"))
        .expect("read docs/")
        .map(|entry| entry.expect("docs/ entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    pages.sort();
    pages
}

/// `README.md` and every page of `docs/`, in that order.
pub fn readme_and_docs() -> Vec<PathBuf> {
    let mut pages = vec![repo().join("README.md")];
    pages.extend(docs_pages());
    pages
}

/// The lines outside fenced code blocks, with their line numbers (from 0).
fn lines_outside_fences(markdown: &str) -> Vec<(usize, &str)> {
    let mut in_fence = false;
    let mut lines = Vec::new();
    for (number, line) in markdown.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        } else if !in_fence {
            lines.push((number, line));
        }
    }
    lines
}

/// The page without its fenced code blocks, where `#` and `](` mean other things.
pub fn prose(markdown: &str) -> String {
    let mut out = String::new();
    for (_, line) in lines_outside_fences(markdown) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A fenced code block: the word after the opening fence ("" for none), the
/// lines between the fences, and the number of the first of them (from 1).
pub struct Fence {
    pub lang: String,
    pub body: String,
    pub line: usize,
}

/// The fenced code blocks of a page, in order.
pub fn fences(md: &str) -> Vec<Fence> {
    let mut fences = Vec::new();
    let mut current: Option<Fence> = None;
    for (number, line) in md.lines().enumerate() {
        let fence_line = line.trim_start().strip_prefix("```");
        match (&mut current, fence_line) {
            (Some(_), Some(_)) => fences.extend(current.take()),
            (Some(fence), None) => {
                fence.body.push_str(line);
                fence.body.push('\n');
            }
            (None, Some(info)) => {
                current = Some(Fence {
                    lang: info.split_whitespace().next().unwrap_or("").to_string(),
                    body: String::new(),
                    line: number + 2,
                });
            }
            (None, None) => {}
        }
    }
    fences
}

/// The body of every ```` ```toml ```` fence in a markdown document.
pub fn toml_fences(md: &str) -> Vec<String> {
    fences(md)
        .into_iter()
        .filter(|fence| fence.lang == "toml")
        .map(|fence| fence.body)
        .collect()
}

/// An inline code span with its text on one line and the number (from 1) of
/// the line it starts on.
pub struct Span {
    pub line: usize,
    pub text: String,
    /// The text after it up to the next blank line, line breaks kept.
    pub after: String,
    /// Where it is in the markdown, its ticks included.
    pub range: Range<usize>,
}

/// The inline code spans outside fenced blocks. A span may wrap over lines of
/// a paragraph but not over a blank line.
pub fn inline_spans(md: &str) -> Vec<Span> {
    let mut paragraphs: Vec<Vec<(usize, &str)>> = Vec::new();
    let mut previous = None;
    for (number, line) in lines_outside_fences(md) {
        if line.trim().is_empty() {
            previous = None;
            continue;
        }
        if previous.is_none_or(|p| p + 1 != number) {
            paragraphs.push(Vec::new());
        }
        paragraphs.last_mut().unwrap().push((number + 1, line));
        previous = Some(number);
    }
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(md.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut spans = Vec::new();
    for paragraph in paragraphs {
        // The lines of a paragraph follow each other in `md`, so the text below
        // is a slice of it from here.
        let base = line_starts[paragraph[0].0 - 1];
        let mut text = String::new();
        let mut starts = Vec::new();
        for (number, line) in &paragraph {
            starts.push((text.len(), *number));
            text.push_str(line);
            text.push('\n');
        }
        let line_at = |offset: usize| starts.iter().rev().find(|(s, _)| *s <= offset).unwrap().1;
        let run_at = |from: usize| text[from..].bytes().take_while(|b| *b == b'`').count();
        let mut i = 0;
        while i < text.len() {
            if text.as_bytes()[i] != b'`' {
                i += 1;
                continue;
            }
            let ticks = run_at(i);
            let mut j = i + ticks;
            let close = loop {
                match text[j..].find('`') {
                    None => break None,
                    Some(at) => {
                        let found = j + at;
                        let n = run_at(found);
                        if n == ticks {
                            break Some(found);
                        }
                        j = found + n;
                    }
                }
            };
            let Some(close) = close else {
                i += ticks;
                continue;
            };
            spans.push(Span {
                line: line_at(i),
                text: text[i + ticks..close]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                after: text[close + ticks..].to_string(),
                range: base + i..base + close + ticks,
            });
            i = close + ticks;
        }
    }
    spans
}

/// The rows of tables outside fences, without the `---` row, with line numbers
/// (from 1). Cells split on an unescaped `|`; `\|` becomes `|`.
pub fn table_rows(md: &str) -> Vec<(usize, Vec<String>)> {
    let mut rows = Vec::new();
    for (number, line) in lines_outside_fences(md) {
        let Some(inner) = line.trim().strip_prefix('|') else {
            continue;
        };
        let mut cells = vec![String::new()];
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&'|') => {
                    chars.next();
                    cells.last_mut().unwrap().push('|');
                }
                '|' => cells.push(String::new()),
                c => cells.last_mut().unwrap().push(c),
            }
        }
        if cells.last().is_some_and(|c| c.trim().is_empty()) {
            cells.pop();
        }
        let cells: Vec<String> = cells.iter().map(|c| c.trim().to_string()).collect();
        let divider = cells
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':')));
        if !divider {
            rows.push((number + 1, cells));
        }
    }
    rows
}

/// A table outside fences: its header cells, and its body rows with their line
/// numbers (from 1).
pub struct Table {
    /// The line of the header row.
    pub line: usize,
    pub header: Vec<String>,
    pub rows: Vec<(usize, Vec<String>)>,
}

/// The tables of a page. A body row stands right under the row before it, or
/// under the `---` row below the header; any other row starts a table.
pub fn tables(md: &str) -> Vec<Table> {
    let mut tables: Vec<Table> = Vec::new();
    for (line, cells) in table_rows(md) {
        let last = tables
            .last()
            .map(|table| table.rows.last().map_or(table.line + 1, |row| row.0));
        match tables.last_mut() {
            Some(table) if last == Some(line - 1) => table.rows.push((line, cells)),
            _ => tables.push(Table {
                line,
                header: cells,
                rows: Vec::new(),
            }),
        }
    }
    tables
}

/// The text with `**` dropped and every whitespace run as one space, so a phrase
/// is found wherever the paragraph wraps.
pub fn collapsed(text: &str) -> String {
    text.replace("**", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A generated block: what stands after `settings:` in its opening marker, the
/// lines between the markers, and the line of the opening marker (from 1).
pub struct Generated {
    pub names: String,
    pub body: String,
    pub line: usize,
}

/// The generated blocks of a page, the counterpart of `without_generated`.
pub fn generated_blocks(markdown: &str) -> Vec<Generated> {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut blocks = Vec::new();
    let mut open: Option<Generated> = None;
    for (number, marker) in markers(markdown) {
        match (marker, open.take()) {
            (Marker::Open(names), _) => {
                open = Some(Generated {
                    names,
                    body: String::new(),
                    line: number + 1, // `number` counts from 0, `line` from 1
                })
            }
            (Marker::Close, Some(mut block)) => {
                // The first line after the opening marker, from 0, is `block.line`.
                let first_inside = block.line;
                for line in &lines[first_inside..number] {
                    block.body.push_str(line);
                    block.body.push('\n');
                }
                blocks.push(block);
            }
            (_, still) => open = still,
        }
    }
    blocks
}

/// Gives headings the anchors GitHub gives them: the slug, and `slug-1`, `slug-2`
/// from the second use on.
#[derive(Default)]
pub struct Numbering(HashMap<String, usize>);

impl Numbering {
    pub fn number(&mut self, heading: &str) -> String {
        static LINK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").unwrap());
        let slug: String = LINK
            .replace_all(heading.trim(), "$1")
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect();
        let repeats = self.0.entry(slug.clone()).or_insert(0);
        *repeats += 1;
        match *repeats {
            1 => slug,
            n => format!("{slug}-{}", n - 1),
        }
    }
}

pub struct Heading {
    /// The line the heading is on, counted from 0.
    pub line: usize,
    pub level: usize,
    pub text: String,
    pub anchor: String,
}

/// The headings of a page in order, with the anchors GitHub gives them.
pub fn headings(markdown: &str) -> Vec<Heading> {
    let mut numbering = Numbering::default();
    let mut headings = Vec::new();
    for (line, text) in lines_outside_fences(markdown) {
        let title = text.trim_start_matches('#');
        let level = text.len() - title.len();
        if level == 0 || !title.starts_with(' ') {
            continue;
        }
        headings.push(Heading {
            line,
            level,
            text: title.trim().to_string(),
            anchor: numbering.number(title),
        });
    }
    headings
}

/// What a link can point at: the headings and the `<a id="...">` tags.
pub fn anchors(markdown: &str) -> BTreeSet<String> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<a id="([^"]+)">"#).unwrap());
    let mut anchors: BTreeSet<String> = headings(markdown).into_iter().map(|h| h.anchor).collect();
    anchors.extend(
        TAG.captures_iter(&prose(markdown))
            .map(|c| c[1].to_string()),
    );
    anchors
}

pub enum Marker {
    /// `<!-- settings: a, b -->`, with the names after the colon.
    Open(String),
    /// `<!-- /settings -->`
    Close,
    /// A line that looks like a marker but is not written exactly so.
    Bad,
}

/// The markers of a page with their line numbers (from 0). A marker is alone on its line
/// from column 0, with no space after it, and counts inside fenced code too:
/// `dev/scripts/build-docs-site` doesn't tell the two apart.
pub fn markers(markdown: &str) -> Vec<(usize, Marker)> {
    markdown
        .lines()
        .enumerate()
        .filter_map(|(line, text)| {
            let marker = if text == "<!-- /settings -->" {
                Marker::Close
            } else if let Some(names) = text
                .strip_prefix("<!-- settings: ")
                .and_then(|rest| rest.strip_suffix(" -->"))
            {
                Marker::Open(names.to_string())
            } else if text.contains("<!--")
                && text.to_lowercase().contains("settings")
                && !text.starts_with("<!-- description: ")
            {
                Marker::Bad
            } else {
                return None;
            };
            Some((line, marker))
        })
        .collect()
}

/// The page without its generated blocks, markers included.
pub fn without_generated(markdown: &str) -> String {
    let markers: HashMap<usize, Marker> = markers(markdown).into_iter().collect();
    let mut inside = false;
    let mut out = String::new();
    for (number, line) in markdown.lines().enumerate() {
        match markers.get(&number) {
            Some(Marker::Open(_)) => inside = true,
            Some(Marker::Close) => {
                inside = false;
                continue;
            }
            _ => {}
        }
        if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub const REFERENCE: &str = include_str!("../../config.reference.toml");

/// The reference text from a `# ## <heading>` doc heading up to the next
/// same-level heading (or EOF). The heading is matched only at the start of a
/// line, so a heading string can't accidentally hit a substring inside prose.
pub fn reference_section(heading: &str) -> &'static str {
    let start = REFERENCE
        .match_indices(heading)
        .map(|(i, _)| i)
        .find(|&i| i == 0 || REFERENCE.as_bytes()[i - 1] == b'\n')
        .unwrap_or_else(|| panic!("config.reference.toml is missing heading {heading:?}"));
    let body = &REFERENCE[start..];
    let end = body[heading.len()..]
        .find("\n# ## ")
        .map_or(body.len(), |i| heading.len() + i);
    &body[..end]
}

/// The `# #` comment lines (prefix stripped) directly under each `# # <marker>`
/// line in `section`, one inner `Vec` per marker occurrence. A block runs from
/// its marker to the next blank comment (`# #`), nested `#`, or non-comment
/// line.
pub fn marker_blocks(section: &str, is_marker: impl Fn(&str) -> bool) -> Vec<Vec<&str>> {
    let lines: Vec<&str> = section.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let opens = lines[i]
            .strip_prefix("# #")
            .is_some_and(|rest| is_marker(rest.trim()));
        if !opens {
            i += 1;
            continue;
        }
        i += 1;
        let mut block: Vec<&str> = Vec::new();
        while i < lines.len() {
            let Some(body) = lines[i].strip_prefix("# #") else {
                break;
            };
            if body.trim().is_empty() || body.starts_with('#') {
                break;
            }
            block.push(body);
            i += 1;
        }
        blocks.push(block);
    }
    blocks
}

/// The `name — description` entries of a block: the lines at its shallowest
/// indent, each with the deeper lines below it.
pub fn entries(block: &[&str]) -> Vec<(String, String)> {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let base = block.iter().map(|line| indent(line)).min().unwrap_or(0);
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in block {
        if indent(line) > base {
            if let Some((_, description)) = entries.last_mut() {
                description.push_str(&format!(" {}", line.trim()));
            }
        } else if let Some((name, description)) = line.split_once('\u{2014}') {
            entries.push((name.trim().into(), description.trim().into()));
        }
    }
    entries
}

/// The field names documented under every `# # Supported fields:` block in
/// `section`. Multiple markers in a section are unioned.
pub fn documented_fields(section: &str) -> BTreeSet<String> {
    marker_blocks(section, |line| line == "Supported fields:")
        .iter()
        .flat_map(|block| entries(block))
        .map(|(name, _)| name)
        .filter(|name| !name.is_empty() && !name.contains(char::is_whitespace))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "\
Text with `one` and a span that
wraps `over two lines` and ``a ` tick``.

```bash
echo `not a span`
```

| Key | Command |
| --- | --- |
| `a \\| b` | plain |

<!-- settings: x, y -->
inside
<!-- /settings -->
";

    #[test]
    fn fences_give_language_body_and_first_line() {
        let found = fences(PAGE);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].lang, "bash");
        assert_eq!(found[0].body, "echo `not a span`\n");
        assert_eq!(found[0].line, 5);
    }

    #[test]
    fn inline_spans_wrap_and_skip_fences() {
        let texts: Vec<(usize, String)> = inline_spans(PAGE)
            .into_iter()
            .map(|s| (s.line, s.text))
            .collect();
        assert_eq!(
            texts,
            [
                (1, "one".to_string()),
                (2, "over two lines".to_string()),
                (2, "a ` tick".to_string()),
                (10, "a \\| b".to_string()),
            ]
        );
    }

    #[test]
    fn a_span_knows_where_it_is() {
        let found: Vec<&str> = inline_spans(PAGE)
            .into_iter()
            .map(|s| &PAGE[s.range])
            .collect();
        assert_eq!(
            found,
            ["`one`", "`over two lines`", "``a ` tick``", "`a \\| b`"]
        );
    }

    #[test]
    fn a_span_knows_the_rest_of_its_paragraph() {
        let spans = inline_spans("`Mod` +\ndrag it.\n\nNext paragraph.\n");
        assert_eq!(spans[0].after, " +\ndrag it.\n");
    }

    #[test]
    fn table_cells_unescape_the_pipe() {
        let rows = table_rows(PAGE);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[1],
            (10, vec!["`a | b`".to_string(), "plain".to_string()])
        );
    }

    #[test]
    fn tables_split_where_a_new_header_starts() {
        let page = "| A | B |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n\n| C |\n| --- |\n| 5 |\n";
        let found: Vec<(usize, Vec<String>, Vec<usize>)> = tables(page)
            .into_iter()
            .map(|t| (t.line, t.header, t.rows.iter().map(|r| r.0).collect()))
            .collect();
        assert_eq!(
            found,
            [
                (1, vec!["A".to_string(), "B".to_string()], vec![3, 4]),
                (6, vec!["C".to_string()], vec![8]),
            ]
        );
    }

    #[test]
    fn generated_blocks_and_collapsed_text() {
        let blocks = generated_blocks(PAGE);
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            (blocks[0].names.as_str(), blocks[0].body.as_str()),
            ("x, y", "inside\n")
        );
        assert_eq!(blocks[0].line, 12);
        assert_eq!(collapsed("a **bold**\n  word"), "a bold word");
    }
}

//! Links inside the README and the pages of `docs/` must lead somewhere: the
//! file exists, the heading or `<a id>` exists, and the site lists every page. So
//! must the old addresses of the pages and the links on the landing page. Every page
//! has what search engines show.

use std::collections::{BTreeMap, BTreeSet};

use regex::Regex;

mod docs_common;
use docs_common::{anchors, docs_pages, prose, read, repo};

#[test]
fn relative_links_lead_to_a_file_and_a_heading() {
    let link = Regex::new(r"\]\(([^)\s]+)[^)]*\)").unwrap();
    let mut pages = docs_pages();
    pages.push(repo().join("README.md"));
    let mut dead = Vec::new();
    for page in &pages {
        let text = prose(&read(page));
        for target in link.captures_iter(&text).map(|c| c[1].to_string()) {
            if target.contains("://") || target.starts_with("mailto:") {
                continue;
            }
            let (path, anchor) = target.split_once('#').unwrap_or((&target, ""));
            let file = match path {
                "" => page.clone(),
                path => page.parent().unwrap().join(path),
            };
            let found = !path.starts_with('/')
                && file.exists()
                && (anchor.is_empty() || anchors(&read(&file)).contains(anchor));
            if !found {
                dead.push(format!("{}: {target}", page.display()));
            }
        }
    }
    assert!(dead.is_empty(), "dead links:\n{}", dead.join("\n"));
}

/// The menu's `[Title]()` entries are drafts of pages that don't exist yet; the
/// pattern needs a target, so they name no page. `docs/README.md` is the site's
/// `index.md`.
#[test]
fn the_site_lists_every_docs_page() {
    let link = Regex::new(r"\]\(([^)]+)\)").unwrap();
    let summary = read(&repo().join("dev/site/src/SUMMARY.md"));
    let listed: BTreeSet<String> = link
        .captures_iter(&summary)
        .map(|c| c[1].to_string())
        .collect();
    let pages: BTreeSet<String> = docs_pages()
        .iter()
        .map(|page| page.file_name().unwrap().to_string_lossy().into_owned())
        .map(|page| {
            if page == "README.md" {
                "index.md".into()
            } else {
                page
            }
        })
        .collect();
    assert_eq!(listed, pages, "dev/site/src/SUMMARY.md against docs/");
}

/// On GitHub the list in `docs/README.md` stands in for the menu of the site.
#[test]
fn the_list_of_all_pages_is_the_menu_of_the_site() {
    // The titles of the groups too: `# Start` in the menu, `**Start:**` in the list.
    let entry = Regex::new(r"(?m)\[[^\]]+\]\([^)]+\)|^# .+$|^\*\*.+:\*\*$").unwrap();
    let entries = |text: &str| -> Vec<String> {
        entry
            .find_iter(text)
            .map(|m| m.as_str().trim_matches(['#', '*', ':', ' ']).to_string())
            .filter(|entry| entry != "Summary" && entry != "[Overview](index.md)")
            .collect()
    };
    let overview = read(&repo().join("docs/README.md"));
    let (_, list) = overview.split_once("\n## All pages\n").expect("a list");
    let menu = read(&repo().join("dev/site/src/SUMMARY.md"));
    assert_eq!(
        entries(list),
        entries(&menu),
        "`## All pages` in docs/README.md against dev/site/src/SUMMARY.md"
    );
}

/// Whether `page.html#heading`, an address below `docs/` on the site, exists.
fn is_on_the_site(address: &str) -> bool {
    let (page, anchor) = address.split_once('#').unwrap_or((address, ""));
    let name = match page {
        "" | "index.html" => Some("README"),
        page => page.strip_suffix(".html"),
    };
    let Some(name) = name else { return false };
    let file = repo().join(format!("docs/{name}.md"));
    file.exists() && (anchor.is_empty() || anchors(&read(&file)).contains(anchor))
}

#[test]
fn old_addresses_lead_to_a_page_and_a_heading() {
    let redirects: BTreeMap<String, BTreeMap<String, String>> =
        serde_json::from_str(&read(&repo().join("dev/site/redirects.json"))).unwrap();
    let mut dead = Vec::new();
    for (page, moved) in &redirects {
        if !is_on_the_site(page) {
            dead.push(page.clone());
        }
        for (heading, target) in moved {
            if !is_on_the_site(target) {
                dead.push(format!("{page}#{heading}: {target}"));
            }
        }
    }
    assert!(
        dead.is_empty(),
        "dead targets in dev/site/redirects.json:\n{}",
        dead.join("\n")
    );
}

#[test]
fn links_of_the_landing_page_into_the_docs_lead_to_a_page_and_a_heading() {
    let website = repo().join("website");
    assert!(
        website.join("index.html").exists(),
        "website/index.html is missing: the website and the docs land together"
    );
    let link = Regex::new(r#"["'](?:https://docs\.driftwm\.dev/|docs/)([^"'\s]*)["']"#).unwrap();
    let mut checked = 0;
    let mut dead = Vec::new();
    for entry in std::fs::read_dir(&website).expect("read website/") {
        let path = entry.expect("website/ entry").path();
        if path
            .extension()
            .is_none_or(|ext| ext != "html" && ext != "js")
        {
            continue;
        }
        for link in link.captures_iter(&read(&path)) {
            checked += 1;
            if !is_on_the_site(&link[1]) {
                dead.push(format!("{}: docs/{}", path.display(), &link[1]));
            }
        }
    }
    assert!(checked > 0, "found no links into docs/ in website/");
    assert!(dead.is_empty(), "dead links:\n{}", dead.join("\n"));
}

/// `dev/scripts/build-docs-site` takes the title and the description that search engines
/// show from these two lines, and runs only for a release.
#[test]
fn every_page_has_a_title_and_a_description_of_its_own() {
    let head = Regex::new(r"^# (.+)\n\n<!-- description: (.+\.) -->\n").unwrap();
    let mut seen = BTreeSet::new();
    for page in docs_pages() {
        let text = read(&page);
        let head = head.captures(&text).unwrap_or_else(|| {
            panic!(
                "{} must start with a heading and, after an empty line, \
                 `<!-- description: One sentence. -->`",
                page.display()
            )
        });
        for text in [&head[1], &head[2]] {
            assert!(
                seen.insert(text.to_string()),
                "{}: another page has {text:?} too",
                page.display()
            );
        }
    }
}

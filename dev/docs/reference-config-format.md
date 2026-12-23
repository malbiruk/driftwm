# `config.reference.toml` format

`config.reference.toml` is both a working config (copy it, uncomment what you
want) and the single source of truth that two tools parse:

- a **test** that asserts the documented defaults match the compiled-in defaults
  (so the file can never silently drift from the code), and
- a **doc generator** that renders the file into the pages of `docs/`.

For that to work the file follows a small, strict grammar. This is the contract.

## Line types

| Line                                      | Meaning                                                                                                  |
| ----------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `[section]` / `[[section]]` (uncommented) | Section header. Always preceded by a blank line.                                                         |
| `# [section]` (col-0, one space)          | An inert section (`[navigation.bookmarks]`): reconstructed and rendered like an uncommented header.      |
| `# key = value` (col-0, one space)        | A **default**. Uncomment it (drop the leading `# `) to override. May carry an inline gloss.              |
| `# key = value  # note`                   | Inline gloss — the default's terse description.                                                          |
| `<spaces># …` (leading whitespace)        | Gloss **continuation** — wraps the inline gloss above it, aligned under its `#`.                         |
| `# # …`                                   | **Description** prose — describes the section (right after the header) or the default(s) that follow it. |
| `# ## <text>`                             | **Doc heading** — a markdown heading in the generated page. TOML-invisible (it's `# #` prose); the field tests find their section by it. |
| `# # Example:` / `# # Example: <label>`   | Start of an **example** block.                                                                           |
| `# # …` after a marker                    | Example **body** — rendered verbatim; it must be valid config (rule 4).                                  |
| `# # Supported fields:`                   | Start of a **field-reference** block; the exhaustiveness tests key on it (see rule 7).                    |
| blank line (no `#`)                       | Hard separator between units.                                                                            |
| `# #` (empty)                             | Soft separator inside a comment block.                                                                   |
| `# # <Title>:` above a `name — …` list    | A **named list** when it stands on its own (see rule 8).                                                 |

## Rules

1. **Single `#` is reserved for active config.** Only a col-0 `# key = value`
   line is a default, and a col-0 `# [section]` an inert header. Everything else
   commentary is `# #` (or a leading-whitespace
   gloss continuation). A `# #` line is never active config.

2. **All of a section's prose lives AFTER its `[header]`, never before.** The
   header comes first; its description, then its defaults, then its examples.
   For a group of subtables (`[mouse.on-window]`, `[gestures.anywhere]`, …) the
   shared vocabulary docs go after the parent section's defaults, as a lead-in.

3. **Blank line vs `# #`:**
   - A **blank line** means you've _left_ the comment block — it separates
     sections, or groups of related defaults within a section, or closes an
     example block.
   - A **`# #` line** means you're _still inside_ one comment block — a paragraph
     break in prose, or the divider between sibling examples under one marker.

4. **Examples** are introduced by exactly one `# # Example[: label]` marker.
   Sibling examples within a block are separated by a blank `# #` line. The block
   ends at a blank line, a default, a section header, or another marker. Bodies
   are rendered as-is, and each must parse in its section without warnings. A body
   without a header of its own is parsed in parts, split at the `# #` lines, so
   alternatives that set the same key need one between them (e.g. four `type`/`path`
   backgrounds).

5. **Header-less doc blocks.** Arrays-of-tables with no scalar defaults
   (`[[outputs]]`, `[[window_rules]]`, `[[layer_rules]]`) and the tables inside them
   (`[outputs.hot_corners]`) have no `[section]` header — they exist
   only in examples. They are documented as a standalone `# #` prose +
   `# # Example:` block, introduced by a `# ## <title>` doc heading (since there
   is no `[section]` line for the generator to title them from), and rendered as
   their own doc sections.

6. **Doc headings.** A `# ## <text>` line is a markdown
   heading emitted into the generated docs page only. It is `# #` prose, so TOML
   never sees it and the reconstruction tests skip it. Use it to title the
   header-less doc blocks; a real `[[outputs]]` / `[[window_rules]]` header can't
   serve that role because an empty one would spawn a phantom output/rule when
   the file is copied.

7. **`Supported fields:` blocks.** A `# # Supported fields:` line opens a field
   reference. Each entry is a `# #   name — description` line, with `name` at the
   block's shallowest indent and wrapped continuation lines indented deeper (they
   align under the description). The block ends at a blank comment line (`# #`), a
   doc heading, or a non-comment line. The generator turns each entry into a field
   (a `###` heading with its description, and its deeper `value — description`
   lines as bullets); the marker line is not shown. It also works in a section
   with settings: the fields stand among them in the order of the file. In the
   `# ## Outputs`, `# ## Hot corners`, `# ## Window rules` and `# ## Layer rules`
   sections the config-reference exhaustiveness tests key
   on this marker to cross-check the documented field names against serde's
   accepted set in both directions. A key that the code reads only to say where it
   went has no entry, and the test names it. Under a `[section]` header, each entry also
   counts as the setting `<section>.<name>` for the test that every config field
   is documented. By convention an array-of-tables section
   (`[[window_rules]]`, `[[layer_rules]]`, `[[outputs]]`) has one such block listing every field, but
   multiple blocks are valid — the tests union the entries across every marker in
   the section.

8. **Named lists.** A `name — description` list whose title, the line directly
   above it, ends with a colon (`# # Window actions:`) is a part of its own. The
   part's name is the title up to the first `(` or `,`, in lower case with hyphens:
   `Gesture types (2 to 5 fingers):` is `gesture-types`. The page shows a table with
   the header `Action` if the title ends in "actions", else the title without its
   final `s`; deeper lines go into the cell of their entry. A list in the comment
   block of a setting or a binding belongs to it and stays bullets. The lists in
   `[keybindings]` whose title ends in `actions:` hold every action once; a test
   compares them with the code.

9. **Default bindings** (`# "combo" = "action"  # what it does`) need a gloss,
   which becomes the second cell of their table. Two kinds of rows that follow each
   other are shown as one, with the first gloss there is, if they have no different
   ones: the four arrow keys (`"mod+up" = "focus-nearest up"`, …), and digits that
   go up by one (`"mod+1" = "go-to-bookmark 1"`, …). Prose directly above a row
   starts a new table, so it can be the title of a group (`# # Windows:`). Prose in
   the comment block of a row goes where the table goes.

## Sections and markers

The generator reads the file as a list of sections: each `[section]` or
`# [section]` header, `General` (the keys before the first header), and each
`# ## <title>` doc heading. A doc heading's id is the table named by the first
`# # Example` body that starts with `[[name]]` or `[name]`. A section holds three
kinds of items: settings (a default, with the prose above it and any example or
paragraph under it up to the next blank line), fields (the `Supported fields:`
entries), and text, which has parts:

| Name                 | What                                                   |
| -------------------- | ------------------------------------------------------ |
| `<section>.defaults` | the tables of default bindings with their prose        |
| `<section>.<list>`   | a named list, for example `keybindings.window-actions` |
| `<section>.text`     | everything else: prose and examples                    |

The names of the settings, fields and parts of a section all differ.

A page of `docs/` shows the items of one section between `<!-- settings: a, b -->`
and `<!-- /settings -->`, each alone on its line, from column 0, with no space after
it. A name is a section id (all its items), `<section>.<key>` (one setting or field;
`general` keys need no prefix) or a part of the text; all names of a marker belong to
one section. `outputs.hot_corners` is a section, and in a marker that starts with
another name of `outputs` it is the field. Each setting, field and part must be named
on exactly one page.

The block shows the text of the section, then a label (`In `[section]`:`) and the
settings and fields; a section of text alone starts with its label, and a block of
named lists has none. A gloss or a field description becomes a sentence, with a
capital and a full stop, so start it with a word and not with a value (`whether the
trackpad is on`, not `false = off`).

A page can tell a part of the text in its own words: `RETOLD` in
`tests/config_docs_test.rs` lists the part, the page and a checksum of the text, and no
marker names it.

`<!-- settings: all -->` in `docs/config.md` fills a table of every setting, with a
link to each page that has text of a section but none of its settings.
`UPDATE_CONFIG_DOCS=1 cargo test --test config_docs_test` writes the blocks.

## Invariants

- **Reconstruction.** Take every col-0 `# key = value` and `# [section]` line,
  strip the leading `# `, keep the uncommented `[section]` headers, drop everything else → the
  result is valid TOML and equals the compiled-in defaults. The test does exactly
  this and compares against `Config::from_toml("")`. It also sets `disable_defaults` to
  all four kinds, so the test fails when the reference lacks a default binding.
- **Determinism.** Default bindings are pure (`default_bindings` takes no
  environment), so `[keybindings]` / `[mouse.*]` / `[gestures.*]` reconstruct to a
  fixed map. Runtime-detected values (terminal/launcher) are actions
  (`exec-terminal` / `exec-launcher`), not baked-in commands.
- **Inherit sentinels.** A field whose real default is "unset / inherit from the
  environment" still gets a concrete, uncomment-able default by spelling that
  state explicitly and having the code normalize it back to unset: `theme = "none"`
  / `size = 0` (cursor), `click_method = "none"` (trackpad), `type = "default"`
  (background). These reconstruct to the same `Config` as omitting the field, so
  they satisfy the reconstruction invariant — don't "correct" them to a literal
  value.

# Testing

The test-suite map and the few rules that keep it trustworthy. Everything runs
under `cargo test` — no display, GPU, or root — and CI adds `--include-ignored`
(see the rules below).

## The map

- **Unit tests** — `#[cfg(test)]` modules across `src/` (canvas math, config
  parsing, membership, …). Pure logic; smithay glue (handlers, delegates) is
  deliberately untested — see [caveats.md](caveats.md).
- **Integration tests** — `tests/*.rs`, linking the lib crate: config
  parse/docs-sync gates, canvas transforms, snap, window-rule matching. One,
  `tests/msg_screenshot_stdout_test.rs`, runs the built `driftwm msg` client as
  a subprocess against a fake IPC socket instead.
- **Layer imports** — `tests/layer_imports_test.rs` reads the sources and refuses
  an import from a directory that `grabs/`, `render/`, `backend/` or `ipc/` may
  not use, and a draw under a multi-GPU frame outside `src/render/bridge.rs`. The
  table at its top is the list.
- **Stage proptest harness** — `src/stage/tests.rs` (`mod harness`): random
  op-histories (map/close/crash/fullscreen/pin/fit/cluster/hotplug/auto-place)
  drive the real `Stage` alongside a model of `DriftWm` policy, with structural
  invariants checked after every op. This layer found the suspended-pin
  output-unplug bug.
- **Random captures** — `src/tests/capture_rule_random.rs`: what can happen to
  windows, panels, pointer images and X11 popups, done at random with
  `capture = false` and without it side by side, and every way a picture leaves
  read after each step. The two screens have to be equal to the last bit. The
  seeds are fixed, a failure prints its seed and the steps, and
  `PROPTEST_CASES` sets how many run.
- **Config robustness proptests** — `tests/config_robustness_test.rs`:
  arbitrary and hostile TOML through `Config::from_toml_collect` must never
  panic — the mechanical form of the hot-reload "a bad edit never crashes"
  promise.
- **In-process conformance fixture** — `src/tests/` (bin-crate unit tests): a
  real `DriftWm` runs headless (`backend = None`), real wayland-client test
  clients connect over socketpairs, and one `Fixture::dispatch()` pumps the
  whole graph deterministically. `verify_stage_invariants` runs on every
  dispatch, so a state leak aborts the test and an in-process deadlock becomes
  a hang you can't miss. Covers the layer nothing else reaches: protocol
  wiring, configure sequences as the client sees them, crash paths, focus
  timing. Start reading at `src/tests/window_opening.rs` — the idiom is
  map → roundtrip → snapshot/assert, and new scenarios should read as
  specification sentences. A sized canvas has its own files:
  `src/tests/home.rs` (`[navigation] home`), `canvas_state.rs` (`msg state`
  and its events), `canvas_camera.rs` (the camera rule), `canvas_fence.rs`
  (the fence under a fixed size), `canvas_windows.rs` (`size = "windows"`), and
  the GL scenarios of `canvas_edge_pixels.rs` (the line and the void, on screen
  and in captures). Every scenario is also leak-checked at teardown: the
  fixture's `Drop` tears down all clients and asserts `debug-counters` return to
  the construction-time baseline (opt out with `skip_baseline_check`).
- **Doc command lines** — `commands_in_the_docs_parse` in `src/tests/cli_docs.rs`:
  every `driftwm ...` command in a shell fence, an inline code span or a binding
  string of `README.md`, `docs/*.md` (not the generated `cli.md`),
  `extras/config.toml` and `extras/scripts/*.sh` parses against the clap tree,
  and the words after `msg action` give an action in `parse_action`. A
  `<placeholder>` must be in the one table in the test. A toml block that
  does not parse fails. Each source (fences, spans, `extras/config.toml`,
  `extras/scripts`) must give a minimum number of commands, which catches a
  broken extractor. The extractors are shared from `tests/docs_common/mod.rs`.
- **The IPC pages** — `src/tests/ipc_docs.rs` checks the JSON on
  `docs/ipc-protocol.md`, `docs/ipc.md` and the `--json` replies of `cli.md`
  against `src/ipc/protocol.rs`. Both ways, the request table shows every
  request and screenshot target, the replies every response, and the Events
  section every event. Every example deserializes as its type and has no key
  the type lacks, as serde skips unknown keys. On `cli.md` and in the Responses
  block an example is a reply, `{"Ok":...}` or `{"Err":...}`; in the
  `subscribe` section and the Events block it is an event. A quoted name such
  as `"Fill"` is a variant the code has. `[..]` stands for an empty list, and an
  example with `{..}` is checked for its keys only. Every value an
  `echo ... | socat` sends is a request. A request the page calls wrong is in
  `WRONG_REQUESTS` and must fail. A field table lists every field of its type,
  and a row whose field holds a type names exactly that type's fields and
  variants. A fixture scenario takes every branch of the state-file writer, and
  the keys it writes equal the state-file table. Every `.name` in a `jq`
  program that reads `driftwm msg` output, and every key the Python scripts in
  `extras/scripts` look up, is a protocol name. The names come from the types
  (a serde deserializer walks them from `ROOTS`), so a new field or type needs
  no list updated. A type the deserializer cannot see into fails, unless it is
  an untagged enum listed in `UNTAGGED`. Each count's minimum is about three
  quarters of what the pages had when it was set.
- **Numbers in sentences** — `src/tests/docs_numbers.rs` pins a phrase of a
  page (`"up to 1024 connections"`) to the constant it quotes. A row holds the
  page, the phrase, its count, the code value and the value the phrase was
  written for. When the code changes, update the phrase, then the row; when the
  phrase is gone, put the number back or update the row. A second test finds
  every time whose number is in digits or a word (`30 seconds`, `five seconds`,
  `half a second`, `10 times per second`) outside fences and generated blocks on
  `README.md` and `docs/`, and requires a row or an `UNSOURCED` entry. A time
  with no number (`a second`) counts only where a row names it. A literal a page
  quotes is a named constant first.
- **Shaders** — `src/tests/shader_docs.rs` reads the `glsl` fences of
  `docs/shaders.md` and every `.glsl` under `extras/wallpapers`. Each declares
  only uniforms the renderer provides for its kind of shader (`BG_UNIFORMS` or
  `BG_TEX_UNIFORMS`, plus smithay's own), with the type the page's tables give,
  and every uniform the renderer provides is in those tables, each kind of shader
  checked on its own. The wallpaper table of `docs/background.md` lists the
  files. An ignored GL scenario compiles and draws each whole shader and fails on
  a background error-bar message; a broken source shows the text the page quotes.
- **Keys in sentences** — `tests/docs_keys_test.rs` finds the combos in the prose
  of `README.md` and `docs/`, outside fences and generated blocks: modifiers in a
  span, then ` + ` and a trigger (`` `Mod+Ctrl` + drag ``, `` `Mod` + 3-finger
  swipe ``, `` `Mod+Shift` + arrow ``), a whole combo in one span (`Mod+F`), or a
  range (`` `Mod+1` to `Mod+4` ``). Each is read into the bindings it names, so
  the spelling is free: a mention needs a row of the one table that holds every
  binding it names, and a row needs a mention. A row holds the context, the Mod key and
  the action the default bindings must give. Pins hold a phrase of a page
  instead, for what the walk does not read: bare keys, a gesture or a drag in
  other words, a sentence about `Alt` as Mod (the defaults of driftwm in a
  window) and "no key is set for X". A pin whose phrase is gone is pinned to the
  new words.

  The walk reads gestures told in words too: swipe, pinch, pinch in, pinch out,
  hold or scroll with N fingers, rest N fingers, tap with N fingers then swipe
  with N, and N-finger swipe and the like; "or with N" or "or N" after one goes
  on with it. The words become the trigger as the config spells it (pinch in
  with 4 fingers is `4-finger-pinch-in`), and the config's parsers read it. A
  gesture's device and context come from its own words right after it ("on the
  touchscreen", "over the empty canvas"), else from the words before it in its
  sentence or table cell (the nearest device words; a place right before it or
  at the start of the sentence, after a device or not), else from the words
  after an "or" item right after it. A device not said that way comes from the
  table column, else the section, else is the trackpad. "On the trackpad or a
  touchscreen" names both; the places are "anywhere", "over the empty canvas"
  and "over a window". A row of Anywhere covers all three contexts but those
  where another row names the same binding, and a mention without a context
  needs the only row of its binding. Every count of fingers outside code and
  links is in such a gesture, in a combo, in a pin, or in `NOT_BINDINGS` with
  the reason the test does not read it. An entry that no page has any more
  fails. The checks take the pages as an argument, so unit tests run them on
  made-up pages.

  The same file checks the sheet of shortcuts, `extras/shortcuts.svg`, against
  the bindings `extras/config.toml` gives over the defaults. Each row's key cell
  is read like a combo of the pages, with `Super` as the key itself and not as
  `Mod`, and a cell under FOUR FINGERS as a gesture with that many fingers, in
  all three contexts. `SHEET_WORDS` says what the words of a row mean, by
  column. The rows that tell bindings in words are pins; "Click the island" is
  a pin with no binding. An element other than `<style>`, `<rect>`, `<text>`
  and `<tspan>` in the `<svg>`, a `<text>` of another shape, a comment, a `dx`
  or `dy`, or a sheet size other than the size of the `driftwm-shortcuts`
  window rule fails. `SHEET_EDITS` runs the check on edits of today's sheet and
  config.
- **Listed values** — `tests/docs_values_test.rs` reads the values the reference
  and the pages list against the enums behind them, through `names!` of
  `tests/docs_common`, a `match` that does not compile until a new variant is
  named. Each placeholder of the action list (`<dir>`, `<mode>`, `on|off|toggle`)
  has a row of the placeholder table, and every name it stands for parses for the
  actions that take it; which actions take four directions is read from the text.
  Each key with listed values has a row: every variant is in the key's text and
  loads with no warning, and an item of a definition list is a variant. A limit the
  text states ("up to 1000") is the one the loader clamps to. A `key = value` span
  in the prose loads in a table that has the key, and the actions
  `docs/actions.md` says keep fullscreen are those whose `ends_fullscreen()` is
  false. Aliases are not checked. A key whose text has a list of values or states a limit
  needs a row, or an entry with its reason in a skip list of the test.
- **Rule field classes** — `tests/docs_rule_classes_test.rs` finds the two
  classes of `docs/window-rules.md` by their lead words ("A later rule wins for",
  "added together") and the one of `docs/layer-rules.md` by the first, and reads
  the field names from that sentence. The classes of a page together are the
  fields of the reference's `Supported fields:` under `Window rules` or
  `Layer rules`, minus the match keys it names and the `position` of a layer rule,
  which each surface takes from its own rule. Each field has a row of two
  sample values, and two rules that match one window or layer surface must
  resolve the way its class says. A field with no row, or a row for a field no
  longer listed, fails.
- **Set-up pages** — `tests/docs_setup_test.rs` reads the pages against the repo:
  the Rust version against `Cargo.toml`, the nixpkgs release of `nixos.md` against
  `nix.yml`, the Debian line of `install.md` against `DEPS_APT` of `ci.yml` (two
  named lists give the difference), the options of `nixos.md` against `nix/*.nix`
  and the outputs of `flake.nix`, the units, folders and installed paths against
  `resources/`, the tree and the `Makefile`'s install lines, the variable names in
  backticks against the `src/` code (comments stripped) and `resources/`, the
  reference's `[env]` text against `TOOLKIT_DEFAULTS`, the programs of the default
  `spawn` and `exec` keys against the table of `install.md`, and the image formats
  against the `image` crate. A name that is none of these needs an entry with its
  reason in the list at the top of its test. The Fedora and Arch lines and the TIFF
  claims are not checked. The same file requires every test file that a
  **Checked by** line of [feature-map.md](feature-map.md) names to exist.
- **Paths and fall-back order** — `src/tests/docs_paths.rs` gives the pure variants
  (`config_path_in`, `default_session_path_in`, `socket_path_in`,
  `state_file_dir_for`) the strings the pages write (`~`, `$XDG_RUNTIME_DIR`, ...)
  and requires the result on the page; no test sets an environment variable. The
  terminal and launcher fall-back lists (`TERMINAL_FALLBACKS`,
  `LAUNCHER_FALLBACKS`) must stand in the same order on `install.md`, `actions.md`
  and in the reference.
- **Getting started, walked** — `src/tests/getting_started.rs` walks the
  numbered sections of `docs/getting-started.md` on the default config: the
  keyboard column of the table, the three `Alt` drags (snap, resize, move a
  cluster) and one 4-finger pinch. It does not read the page: each failure
  quotes the sentence it stands for, and either the behaviour goes back or the
  sentence changes with it. Not walked: the trackpad column, the rest of the
  mouse column, the small-trackpad sentence, edge-pan, "the apps end too", and the click that
  relaunches a stand-in. Other pages' prose is not checked.
- **The nested driver** — `dev/scripts/nested` (guide: [nested.md](nested.md);
  by hand, outside `cargo test`): a winit instance inside your own Wayland
  session, driven over IPC; the quick visual and behavioural check before the
  rig.
- **The VM rig** — `dev/rig/` (guide: [rig.md](rig.md); by hand, outside
  `cargo test`): pytest scenarios on the host drive driftwm on its real udev,
  libinput and DRM path inside a QEMU guest, with injected input, `driftwm msg`
  state and screenshots. For what the fixture cannot reach: device handling,
  session start and restore, frame timing, and programs people use
  (`test_app_*`: shells, a browser, recorders). `dev/rig/rig --hw` takes it to
  the machine's own GPU and panel.

## Rules

**Config options end in the reference, and the settings in the docs are generated.**
`config.reference.toml` is the single source of truth for every option
(grammar: [reference-config-format.md](reference-config-format.md)). Adding or
changing an option means documenting it there, putting it on a page of `docs/`,
regenerating with `UPDATE_CONFIG_DOCS=1 cargo test --test config_docs_test`, and
committing the reference and the pages. A page shows the settings of one section between
`<!-- settings: input.trackpad -->` and `<!-- /settings -->`, each marker alone on its
line with no space after it; the names are the section, `<section>.<key>` or a part of
the section's text, such as `<section>.text`. `docs/config.md` lists every setting in a
block `<!-- settings: all -->`.
Never hand-edit between markers. Tests gate the loop: reference examples must
parse warning-free, reference defaults must equal code defaults, every setting,
field and section text must be on exactly one page (the failure names what is on
no page or on two, and any misspelled or unbalanced marker), and the blocks must
be current (the failure lists the stale pages and the command). A page can tell a
section text in its own words instead: it is then in `RETOLD` with a checksum, and a
change of the text fails until someone has read that page again and entered the new
number. Names in backticks on the pages must exist in the reference, in these forms:
`[section]`, `section.key`, `[section] key` (also with ` = value`), `key = value`,
names with an underscore and names with a hyphen (an action, a mouse action, a
trigger or a program); one-word names such as `gap` are not checked
(`names_in_backticks_exist`). The same goes for the hand-written pages:
every `toml` example in the README and `docs/` outside the blocks must parse
warning-free, every relative link and anchor must lead somewhere, also from the old
addresses in `dev/site/redirects.json` and from `website/` (`tests/docs_links_test.rs`),
`dev/site/src/SUMMARY.md` must list every page, `## All pages` in `docs/README.md` must be
the same list, and each page starts with its heading and
a `<!-- description: One sentence. -->` line for search engines.

**Never touch `Space` window APIs — go through the stage.** `clippy.toml`
rejects every `Space` element read and write via `disallowed-methods`; the
stage is the sole window store and `Space` is output-registry only. Applies to
tests too: drive `DriftWm` methods or the fixture. Details in
[caveats.md](caveats.md).

**Proptests run 256 cases in CI; go deeper before merging.** Plain
`cargo test` uses proptest's default 256 cases per property. Work that touches
the stage, layout, or config parsing deserves a deeper local pass:
`PROPTEST_CASES=4000 cargo test` (seconds, not minutes). When proptest finds a
counterexample it writes a seed — under `proptest-regressions/` for a test in
`src/`, beside the source as `tests/<name>.proptest-regressions` for an
integration test — commit it; seeds replay first on every subsequent run,
pinning the bug forever.

**Non-hermetic tests are `#[ignore]`d, not env-gated.** The default
`cargo test` lane stays hermetic and deterministic; anything that steps
outside it carries `#[ignore = "reason"]` and runs via
`cargo test -- --include-ignored` (or `-- --ignored` for just those). CI runs
the full include-ignored lane. Four kinds exist today: the soak/leak scenario
(`src/tests/soak.rs`) churns hundreds of windows and asserts counters, file
descriptors, and RSS all plateau — the fd/RSS assertions are process-wide, so
prefer running it alone (`cargo test --bin driftwm soak -- --ignored`) when
debugging a failure; the real-client scenario
(`src/tests/real_clients.rs`) spawns an actual `foot`/`weston-terminal`
against a private wayland + IPC socket and drives it over the wire,
self-skipping when neither is on `PATH`; the GL scenarios
(`src/tests/render_pixels.rs`, the other `*_pixels.rs`, and more) give the
fixture a real GLES renderer on Mesa's surfaceless EGL platform
(`src/tests/gl.rs`) and assert on what it draws, self-skipping where there is
no EGL/GLES; and the explicit-sync scenarios give the fixture the syncobj
global on a real DRM render node (`src/tests/syncobj.rs`), self-skipping where
no render node can wait on a syncobj, which includes CI. Any driver will do there,
though a session offers the global only on NVIDIA's. Those of
`src/tests/held_buffers.rs` commit real dmabufs and need the GL renderer too, but
put in their own fence (`HeldBuffers::test_fences`): the GPU's may fire before the
test looks. A fifth ignored test, `pull_cost_bench`, only prints timings. smithay keeps
surfaceless displays in a process-global set and terminates one when its last
handle drops, so those scenarios take `gl::lock()` as their first statement and
run one at a time whatever the harness's thread count — a new GL scenario must
do the same. The one exception to self-skipping is
`ci_has_a_surfaceless_renderer_for_the_pixel_tests`, which fails when `CI` is
`true` and no renderer can be made, so a runner that lost its EGL stack cannot
pass every pixel scenario by skipping. Mark any future non-hermetic or
genuinely slow test the same way. The VM rig is not part of `cargo test` or
CI at all: it runs by hand.

**Fixture tests never touch the real session.** Construct configs with the
`config()` helper in `src/tests/mod.rs` + `Fixture::with_config` — the helper
fails the test on any config warning, since a warned line does not run as
written — and never read `~/.config/driftwm/config.toml` (that's what
`DriftWm::new_with_config` is for). Never read or write
`$XDG_RUNTIME_DIR/driftwm`; the test pump deliberately excludes the state-file
writer. Don't set process env vars in tests — the harness is multi-threaded.

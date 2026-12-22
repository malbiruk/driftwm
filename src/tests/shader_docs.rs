//! The shader page and `extras/wallpapers` against the renderer's uniforms, and
//! the background page's wallpaper table against the files. With a GL context,
//! each whole shader also compiles and draws with nothing on the error bar.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use image::{Rgba, RgbaImage};
use regex::Regex;
use smithay::backend::renderer::gles::UniformType;
use smithay::utils::{Physical, Scale, Size};

use super::docs_common::{fences, read, repo, tables};
use super::real::TempDir;
use super::{Fixture, config, gl};
use crate::render::{
    BG_TEX_UNIFORMS, BG_UNIFORMS, OutputRenderElements, SHADER_COMPILE_ERROR, references_uniform,
};
use crate::state::ErrorSource;

const SHADERS_PAGE: &str = "docs/shaders.md";
const BACKGROUND_PAGE: &str = "docs/background.md";
const DECLARATIONS_MIN: usize = 31;

/// Uniforms smithay's prelude adds that the renderer's lists do not name. A plain
/// shader gets `alpha` too, but the page lists it once, with the image's inputs.
const PLAIN_BUILT_INS: &[(&str, &str)] = &[("size", "vec2")];
const TEXTURED_BUILT_INS: &[(&str, &str)] = &[("tex", "sampler2D"), ("alpha", "float")];

/// A `uniform` declaration, possibly of several names: type, then the names.
static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\buniform\s+(?:(?:lowp|mediump|highp)\s+)?(\w+)\s+([^;]+);").unwrap()
});

fn glsl_type(type_: UniformType) -> &'static str {
    match type_ {
        UniformType::_1f => "float",
        UniformType::_2f => "vec2",
        UniformType::_3f => "vec3",
        UniformType::_4f => "vec4",
        other => panic!("{other:?} has no GLSL name in this test: add it"),
    }
}

/// The renderer's uniforms for a plain background shader and for one that
/// samples `tex`, as name to GLSL type.
fn provided(textured: bool) -> BTreeMap<String, String> {
    let (list, built_ins) = if textured {
        (BG_TEX_UNIFORMS, TEXTURED_BUILT_INS)
    } else {
        (BG_UNIFORMS, PLAIN_BUILT_INS)
    };
    list.iter()
        .map(|u| (u.name.to_string(), glsl_type(u.type_).to_string()))
        .chain(
            built_ins
                .iter()
                .map(|(name, type_)| (name.to_string(), type_.to_string())),
        )
        .collect()
}

/// `source` with comments blanked and the line breaks kept.
fn without_comments(source: &str) -> String {
    static COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)//[^\n]*|/\*.*?\*/").unwrap());
    COMMENT
        .replace_all(source, |c: &regex::Captures| {
            c[0].chars().filter(|&ch| ch == '\n').collect::<String>()
        })
        .into_owned()
}

/// What a shader declares: line within the source (from 1), type and name.
fn declared(source: &str) -> Vec<(usize, String, String)> {
    let code = without_comments(source);
    let mut found = Vec::new();
    for m in DECLARATION.captures_iter(&code) {
        let line = code[..m.get(0).unwrap().start()].matches('\n').count() + 1;
        for name in m[2].split(',') {
            found.push((line, m[1].to_string(), name.trim().to_string()));
        }
    }
    found
}

/// A shader is textured when the renderer says so: it declares `sampler2D tex`.
fn is_textured(source: &str) -> bool {
    references_uniform(source, "sampler2D", "tex")
}

struct Shader {
    path: String,
    first_line: usize,
    source: String,
}

/// The one dot grid among the wallpapers: only the file in the root of
/// `extras/wallpapers`. The background page names it in prose, not in its table.
pub(super) const DOT_GRID: &str = "dot_grid.glsl";

/// Every `.glsl` under `extras/wallpapers`, as a path from there, sorted.
pub(super) fn wallpaper_files() -> Vec<String> {
    fn walk(root: &Path, dir: &Path, files: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, files);
            } else if path.extension().is_some_and(|ext| ext == "glsl") {
                files.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    let root = repo().join("extras/wallpapers");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    files
}

/// The shaders that come with driftwm besides the dot grid.
pub(super) fn wallpaper_shaders() -> Vec<String> {
    wallpaper_files()
        .into_iter()
        .filter(|file| file != DOT_GRID)
        .collect()
}

fn shaders() -> Vec<Shader> {
    let page = read(&repo().join(SHADERS_PAGE));
    let from_page = fences(&page)
        .into_iter()
        .filter(|f| f.lang.eq_ignore_ascii_case("glsl"))
        .map(|f| Shader {
            path: SHADERS_PAGE.to_string(),
            first_line: f.line,
            source: f.body,
        });
    let from_files = wallpaper_files().into_iter().map(|file| Shader {
        source: read(&repo().join("extras/wallpapers").join(&file)),
        path: format!("extras/wallpapers/{file}"),
        first_line: 1,
    });
    from_page.chain(from_files).collect()
}

/// A `Name`, `Type` table of the shader page: its line and its `uniform <type>`
/// rows as name to line and GLSL type. `varying` rows do not count.
struct UniformTable {
    line: usize,
    rows: BTreeMap<String, (usize, String)>,
}

/// The two input tables of the page: what every shader gets, and "the same, with
/// these differences" for one that samples an image. Found by their header.
fn input_tables() -> (UniformTable, UniformTable) {
    let page = read(&repo().join(SHADERS_PAGE));
    let mut found: Vec<UniformTable> = tables(&page)
        .into_iter()
        .filter(|t| t.header.len() >= 2 && t.header[0] == "Name" && t.header[1] == "Type")
        .map(|table| UniformTable {
            line: table.line,
            rows: table
                .rows
                .iter()
                .filter_map(|(line, cells)| {
                    let type_ = cells[1].trim_matches('`').strip_prefix("uniform ")?;
                    Some((
                        cells[0].trim_matches('`').to_string(),
                        (*line, type_.trim().to_string()),
                    ))
                })
                .collect(),
        })
        .filter(|t| !t.rows.is_empty())
        .collect();
    assert!(
        found.len() == 2,
        "found {} Name/Type tables of uniforms in {SHADERS_PAGE}, expected the inputs table and \
         the differences table of a textured shader: did a header change, or does a new table \
         need a place in this test?",
        found.len()
    );
    let differences = found.swap_remove(1);
    (found.swap_remove(0), differences)
}

/// What the page says a shader of this kind gets: the first table, and for a
/// textured one without `size`, plus the second.
fn page_kind(textured: bool) -> BTreeMap<String, (usize, String)> {
    let (inputs, differences) = input_tables();
    let mut rows = inputs.rows;
    if textured {
        rows.remove("size");
        rows.extend(differences.rows);
    }
    rows
}

/// Compare the renderer's uniforms for one kind of shader with the page's, both
/// ways. `table_of` gives the line of the table a missing name belongs in.
fn compare_kind(
    kind: &str,
    renderer: &BTreeMap<String, String>,
    page: &BTreeMap<String, (usize, String)>,
    table_of: impl Fn(&str) -> usize,
    problems: &mut Vec<String>,
) {
    for (name, type_) in renderer {
        match page.get(name) {
            None => problems.push(format!(
                "{SHADERS_PAGE}:{}: the table for a {kind} shader has no row for \
                 `uniform {type_} {name}`, which the renderer provides: add one",
                table_of(name)
            )),
            Some((line, written)) if written != type_ => problems.push(format!(
                "{SHADERS_PAGE}:{line}: `{name}` is `uniform {type_}` for a {kind} shader in the \
                 renderer and `uniform {written}` in the table: change the table"
            )),
            Some(_) => {}
        }
    }
    for (name, (line, _)) in page {
        if !renderer.contains_key(name) {
            problems.push(format!(
                "{SHADERS_PAGE}:{line}: a {kind} shader gets `{name}` by the table, and the \
                 renderer does not provide it: remove the row, move it to the other table, or \
                 add the uniform to BG_UNIFORMS or BG_TEX_UNIFORMS in src/render/shaders.rs"
            ));
        }
    }
}

#[test]
fn the_uniforms_of_the_shader_page_are_the_ones_the_renderer_provides() {
    let (inputs, differences) = input_tables();
    let rows = inputs.rows.len() + differences.rows.len();
    assert!(
        rows >= 8,
        "found {rows} uniform rows in the two input tables of {SHADERS_PAGE}, expected at least \
         8: did a header change? or, if the page really lost inputs, lower the minimum here"
    );
    let mut problems = Vec::new();
    compare_kind(
        "plain",
        &provided(false),
        &page_kind(false),
        |_| inputs.line,
        &mut problems,
    );
    let plain = provided(false);
    compare_kind(
        "textured",
        &provided(true),
        &page_kind(true),
        |name| {
            if plain.contains_key(name) {
                inputs.line
            } else {
                differences.line
            }
        },
        &mut problems,
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_uniform_a_shader_declares_is_one_the_renderer_provides() {
    let mut problems = Vec::new();
    let mut declarations = 0;
    let shaders = shaders();
    assert!(
        shaders.len() >= 13,
        "found {} shaders (glsl fences of {SHADERS_PAGE} and files of extras/wallpapers), \
         expected at least 13: did the extractor break? or, if the shaders really went, lower \
         the minimum here",
        shaders.len()
    );
    for shader in &shaders {
        let textured = is_textured(&shader.source);
        let provided = provided(textured);
        let page = page_kind(textured);
        let kind = if textured { "textured" } else { "plain" };
        for (line, type_, name) in declared(&shader.source) {
            declarations += 1;
            let at = format!("{}:{}", shader.path, shader.first_line + line - 1);
            match provided.get(&name) {
                None => problems.push(format!(
                    "{at}: `uniform {type_} {name}` is not one the renderer provides to a \
                     {kind} shader: use a provided name, or add it to the renderer and the table"
                )),
                Some(expected) if *expected != type_ => problems.push(format!(
                    "{at}: `{name}` is declared `{type_}`, the renderer provides `{expected}`: \
                     change the declaration"
                )),
                Some(_) => {}
            }
            if let Some((row, written)) = page.get(&name)
                && *written != type_
            {
                problems.push(format!(
                    "{at}: `{name}` is declared `{type_}`, the table of {SHADERS_PAGE}:{row} says \
                     `{written}`: change the declaration or the table"
                ));
            }
        }
    }
    assert!(
        declarations >= DECLARATIONS_MIN,
        "found only {declarations} uniform declarations in the shaders, expected at least \
         {DECLARATIONS_MIN}: did the extractor break? or, if the shaders really lost them, lower \
         the minimum here"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A fence of the page that is a shader but not tagged `glsl` would escape the
/// checks above.
#[test]
fn a_shader_on_the_shader_page_is_in_a_glsl_fence() {
    let page = read(&repo().join(SHADERS_PAGE));
    let problems: Vec<String> = fences(&page)
        .into_iter()
        .filter(|f| !f.lang.eq_ignore_ascii_case("glsl"))
        .filter(|f| {
            ["gl_FragColor", "void main", "uniform "]
                .iter()
                .any(|word| f.body.contains(word))
        })
        .map(|f| {
            format!(
                "{SHADERS_PAGE}:{}: a `{}` fence holds shader code: tag it ```glsl",
                f.line, f.lang
            )
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn wallpaper_table() -> BTreeMap<String, usize> {
    let page = read(&repo().join(BACKGROUND_PAGE));
    let mut listed = BTreeMap::new();
    for table in tables(&page) {
        if table.header.len() < 2 || table.header[0] != "Folder" || table.header[1] != "Shaders" {
            continue;
        }
        for (line, cells) in table.rows {
            let folder = cells[0].trim_matches('`');
            for name in cells[1].split(',') {
                let name = name.trim().trim_matches('`');
                listed.insert(format!("{folder}/{name}.glsl"), line);
            }
        }
    }
    listed
}

#[test]
fn the_wallpaper_table_lists_the_files_of_extras_wallpapers() {
    let listed = wallpaper_table();
    assert!(
        listed.len() >= 7,
        "found {} shaders in the Folder/Shaders table of {BACKGROUND_PAGE}, expected at least 7: \
         did the table header change? or, if the page really lost shaders, lower the minimum here",
        listed.len()
    );
    let files = wallpaper_shaders();
    assert!(
        wallpaper_files().iter().any(|file| file == DOT_GRID),
        "extras/wallpapers/{DOT_GRID} is missing: {BACKGROUND_PAGE} says the shaders come \
         besides the dot grid"
    );
    let mut problems = Vec::new();
    for file in &files {
        if !listed.contains_key(file) {
            problems.push(format!(
                "extras/wallpapers/{file} is not in the table of {BACKGROUND_PAGE}: add it"
            ));
        }
    }
    for (name, line) in &listed {
        if !files.contains(name) {
            problems.push(format!(
                "{BACKGROUND_PAGE}:{line}: the table lists {name}, and extras/wallpapers has no \
                 such file: remove it from the table"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn write_texture(dir: &Path) -> String {
    let img = RgbaImage::from_fn(4, 3, |x, y| {
        Rgba([(x * 60) as u8, (y * 90) as u8, 128, 255])
    });
    let path = dir.join("texture.png");
    img.save(&path).unwrap();
    path.to_string_lossy().into_owned()
}

/// Draw one frame with `source` as the background shader and return what the
/// error bar says about the background, `None` when this machine has no EGL.
fn error_after_a_frame(source: &str, dir: &Path) -> Option<Option<String>> {
    let renderer = gl::surfaceless_renderer("shader docs")?;
    let path = dir.join("shader.glsl");
    std::fs::write(&path, source).unwrap();
    let texture = if is_textured(source) {
        format!("\ntexture = \"{}\"", write_texture(dir))
    } else {
        String::new()
    };
    let mut f = Fixture::with_config(config(&format!(
        "[background]\ntype = \"shader\"\npath = \"{}\"{texture}\n",
        path.display()
    )));
    f.skip_baseline_check();
    let output = f.add_output(1, (200, 150));
    gl::install(&mut f, renderer);
    f.state().update_output_from_camera();

    let mut backend = f.state().backend.take().expect("renderer installed");
    let elements = crate::render::compose_frame(f.state(), backend.renderer(), &output, Vec::new());
    let refs: Vec<&OutputRenderElements> = elements.iter().collect();
    let frame = crate::render::render_elements_to_rgba(
        backend.renderer(),
        Size::<i32, Physical>::from((200, 150)),
        Scale::from(1.0),
        &refs,
    );
    assert!(frame.is_ok(), "the frame was not drawn: {:?}", frame.err());
    f.state().backend = Some(backend);
    let error = f.state().errors.get(&ErrorSource::Background).cloned();
    f.state().render.remove_output(&output.name());
    gl::uninstall(&mut f);
    Some(error)
}

#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn every_whole_shader_compiles_and_draws_a_frame() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let mut problems = Vec::new();
    let mut checked = 0;
    for shader in shaders() {
        if !shader.source.contains("void main") {
            continue;
        }
        let Some(error) = error_after_a_frame(&shader.source, temp.path()) else {
            return;
        };
        checked += 1;
        if let Some(error) = error {
            problems.push(format!(
                "{}:{}: the error bar says \"{error}\": fix the shader",
                shader.path, shader.first_line
            ));
        }
    }
    assert!(
        checked >= 11,
        "drew only {checked} whole shaders, expected at least 11: did the extractor break? or, \
         if the shaders really went, lower the minimum here"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The text the pages quote is what the bar shows for a shader that does not
/// compile.
#[test]
#[ignore = "needs Mesa surfaceless EGL; run with --include-ignored"]
fn a_broken_shader_shows_the_quoted_error_on_the_bar() {
    let _gl = gl::lock();
    let temp = TempDir::new();
    let Some(error) = error_after_a_frame("void main() { oops; }", temp.path()) else {
        return;
    };
    let error = error.expect("a broken shader puts a message on the error bar");
    assert!(
        error.starts_with(SHADER_COMPILE_ERROR),
        "the error bar says \"{error}\", not \"{SHADER_COMPILE_ERROR}...\": update the \
         constant, the pin in docs_numbers.rs and the page"
    );
}

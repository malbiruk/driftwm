//! The IPC pages against the code: the requests, replies, events and field
//! tables of `docs/ipc-protocol.md` and `docs/ipc.md`, and the `--json` replies
//! of the generated `docs/cli.md`, against `src/ipc/protocol.rs`; the state-file
//! table against the writer in `src/state/persistence.rs`; and the `jq`
//! programs on every page and the scripts in `extras/scripts` against the
//! names of the protocol.
//!
//! The names come from the types: a [`Probe`] deserializer goes down every
//! field and variant from [`ROOTS`] and learns the wire names of each type
//! (renames applied), so a new field or type needs no list updated. A type the
//! probe cannot see into fails, but for the untagged enums of [`UNTAGGED`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserializer;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use serde_json::{Map, Value};
use smithay::utils::Point;

use driftwm::config::Action;

use super::canvas_layer_membership::{commit, create_layer_for};
use super::docs_common::{
    Table, fences, headings, inline_spans, read, readme_and_docs, repo, table_rows, tables,
};
use super::layer_hide_focus::show;
use super::real::TempDir;
use super::{
    Fixture, adopt_last_configure, config, map_top_panel, map_window, park_view, settle,
    tick_until_settled, window_by_app_id,
};
use crate::ipc::dispatch;
use crate::ipc::protocol::{Event, Reply, Request, Response, ScreenshotTarget, WindowSelector};

/// What a type asked a [`Probe`] for at the end of its path.
#[derive(Debug)]
enum Shape {
    Struct(&'static str, &'static [&'static str]),
    Enum(&'static str, &'static [&'static str]),
    /// The fields of a struct variant.
    Variant(&'static [&'static str]),
    /// A map with keys of any name, and the shape of its values.
    Map(Box<Shape>),
    /// A number, a string, a tuple or a unit variant.
    Plain,
    /// serde's own error, also where a type deserializes whatever it is given,
    /// which the probe cannot see into.
    Error(String),
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Shape {}

impl de::Error for Shape {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Shape::Error(msg.to_string())
    }
}

/// A deserializer with no data that goes down `path`, a field or a variant a
/// step, and comes back with what the type there asks for as its error. An
/// option, a list or a map hands it on to what it holds.
#[derive(Clone, Copy)]
struct Probe<'a> {
    path: &'a [&'static str],
}

impl Probe<'_> {
    /// A struct or a struct variant: `here` at the end of the path, and on
    /// into the field the path names before it.
    fn fields<'de, V: Visitor<'de>>(self, here: Shape, visitor: V) -> Result<V::Value, Shape> {
        match self.path {
            [] => Err(here),
            [field, rest @ ..] => visitor.visit_map(Entry {
                key: Some(*field),
                value: Probe { path: rest },
            }),
        }
    }
}

macro_rules! plain {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Shape> {
            Err(Shape::Plain)
        }
    )*};
}

macro_rules! zero {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Shape> {
            visitor.visit_u64(0)
        }
    )*};
}

impl<'de> Deserializer<'de> for Probe<'_> {
    type Error = Shape;

    /// Only a type that takes whatever it is given asks for this. A unit lets
    /// an untagged enum try its variants and fail with its name.
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Shape> {
        visitor.visit_unit()
    }

    plain! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_i128 deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
        deserialize_u128 deserialize_f32 deserialize_f64 deserialize_char deserialize_str
        deserialize_string deserialize_bytes deserialize_byte_buf deserialize_unit
        deserialize_identifier deserialize_ignored_any
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: V,
    ) -> Result<V::Value, Shape> {
        Err(Shape::Plain)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, _: V) -> Result<V::Value, Shape> {
        Err(Shape::Plain)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        _: V,
    ) -> Result<V::Value, Shape> {
        Err(Shape::Plain)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Shape> {
        self.fields(Shape::Struct(name, fields), visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Shape> {
        match self.path {
            [] => Err(Shape::Enum(name, variants)),
            [variant, rest @ ..] => visitor.visit_enum(Entered(variant, Probe { path: rest })),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Shape> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Shape> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Shape> {
        visitor.visit_seq(Element(Some(self)))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Shape> {
        match visitor.visit_map(Entry {
            key: Some("key"),
            value: self,
        }) {
            Err(Shape::Error(err)) => Err(Shape::Error(err)),
            Err(values) if self.path.is_empty() => Err(Shape::Map(Box::new(values))),
            entries => entries,
        }
    }
}

/// A field, a variant or a map key: its name, or 0 to a key that is a number.
struct Key(&'static str);

impl<'de> Deserializer<'de> for Key {
    type Error = Shape;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Shape> {
        visitor.visit_str(self.0)
    }

    zero! {
        deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64 deserialize_i128
        deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64 deserialize_u128
    }

    serde::forward_to_deserialize_any! {
        bool f32 f64 char str string bytes byte_buf option unit unit_struct newtype_struct
        seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

/// A variant on the way down: its name, and the probe for what it holds.
struct Entered<'a>(&'static str, Probe<'a>);

impl<'de, 'a> EnumAccess<'de> for Entered<'a> {
    type Error = Shape;
    type Variant = Probe<'a>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Probe<'a>), Shape> {
        Ok((seed.deserialize(Key(self.0))?, self.1))
    }
}

impl<'de> VariantAccess<'de> for Probe<'_> {
    type Error = Shape;

    fn unit_variant(self) -> Result<(), Shape> {
        Err(Shape::Plain)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Shape> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'de>>(self, _: usize, _: V) -> Result<V::Value, Shape> {
        Err(Shape::Plain)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Shape> {
        self.fields(Shape::Variant(fields), visitor)
    }
}

/// The one entry of a struct or a map: `key`, and the probe for its value.
struct Entry<'a> {
    key: Option<&'static str>,
    value: Probe<'a>,
}

impl<'de> MapAccess<'de> for Entry<'_> {
    type Error = Shape;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Shape> {
        self.key
            .take()
            .map(|key| seed.deserialize(Key(key)))
            .transpose()
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Shape> {
        seed.deserialize(self.value)
    }
}

/// The one entry of a list.
struct Element<'a>(Option<Probe<'a>>);

impl<'de> SeqAccess<'de> for Element<'_> {
    type Error = Shape;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Shape> {
        self.0
            .take()
            .map(|probe| seed.deserialize(probe))
            .transpose()
    }
}

fn probe<T: DeserializeOwned>(path: &[&'static str]) -> Shape {
    match T::deserialize(Probe { path }) {
        Ok(_) => Shape::Error("a value out of no data".to_string()),
        Err(shape) => shape,
    }
}

type ProbeFn = fn(&[&'static str]) -> Shape;

/// The types the JSON on a page starts at, by the names the pages use. Every
/// type they hold is found from here.
const ROOTS: &[(&str, ProbeFn)] = &[
    ("Request", probe::<Request>),
    ("Reply", probe::<Reply>),
    ("Event", probe::<Event>),
];

/// Untagged enums, plain values on the wire: serde tries each variant on the
/// data, so the probe cannot see their names.
const UNTAGGED: &[&str] = &["WindowSelector"];

/// Whether serde's error is that of an enum in `UNTAGGED`.
fn is_untagged(err: &str) -> bool {
    UNTAGGED
        .iter()
        .any(|name| err == format!("data did not match any variant of untagged enum {name}"))
}

/// A struct, an enum, or the fields of a struct variant such as
/// `Request::Move`.
struct Ty {
    name: String,
    is_enum: bool,
    /// The fields of a struct, or the variants of an enum.
    names: &'static [&'static str],
}

impl Ty {
    fn has(&self, name: &str) -> bool {
        self.names.contains(&name)
    }
}

/// What a field or a variant holds.
#[derive(Debug, PartialEq)]
enum Held {
    Plain,
    /// A [`Ty`], by its name.
    Type(String),
    Map(Box<Held>),
}

/// Where the probe finds a type: the root it starts at, and the path down.
struct Place {
    root: ProbeFn,
    path: Vec<&'static str>,
}

#[derive(Default)]
struct Protocol {
    types: BTreeMap<String, Ty>,
    /// By `Type.key`.
    holds: BTreeMap<String, Held>,
}

static PROTOCOL: LazyLock<Protocol> = LazyLock::new(Protocol::discover);

impl Protocol {
    fn discover() -> Self {
        let mut protocol = Self::default();
        let mut queue = Vec::new();
        for (name, root) in ROOTS {
            let place = Place {
                root: *root,
                path: Vec::new(),
            };
            // A root goes by the pages' name: to serde, a `Reply` is a `Result`.
            match root(&[]) {
                Shape::Struct(_, names) => protocol.add(name, false, names, place, &mut queue),
                Shape::Enum(_, names) => protocol.add(name, true, names, place, &mut queue),
                other => panic!("the root {name} is no struct or enum: {other}"),
            }
        }
        while let Some((owner, place)) = queue.pop() {
            let names = protocol.types[&owner].names;
            for key in names {
                let mut path = place.path.clone();
                path.push(*key);
                let shape = (place.root)(&path);
                let here = Place {
                    root: place.root,
                    path,
                };
                let held = protocol.hold(shape, &owner, key, here, &mut queue);
                protocol.holds.insert(format!("{owner}.{key}"), held);
            }
        }
        protocol
    }

    fn hold(
        &mut self,
        shape: Shape,
        owner: &str,
        key: &str,
        place: Place,
        queue: &mut Vec<(String, Place)>,
    ) -> Held {
        let (name, is_enum, names) = match shape {
            Shape::Plain => return Held::Plain,
            Shape::Map(values) => {
                return Held::Map(Box::new(self.hold(*values, owner, key, place, queue)));
            }
            Shape::Error(err) if is_untagged(&err) => return Held::Plain,
            Shape::Error(err) => panic!(
                "the probe cannot see into `{key}` of {owner} ({err}): a `flatten`, a \
                 `deserialize_with` or an untagged enum hides its names. Give the field a typed \
                 struct or enum, or, for an untagged enum, add it to UNTAGGED in \
                 src/tests/ipc_docs.rs"
            ),
            Shape::Struct(name, fields) => (name.to_string(), false, fields),
            Shape::Enum(name, variants) => (name.to_string(), true, variants),
            Shape::Variant(fields) => (format!("{owner}::{key}"), false, fields),
        };
        self.add(&name, is_enum, names, place, queue);
        Held::Type(name)
    }

    /// Adds a type the first time it is reached, to be gone through.
    fn add(
        &mut self,
        name: &str,
        is_enum: bool,
        names: &'static [&'static str],
        place: Place,
        queue: &mut Vec<(String, Place)>,
    ) {
        if let Some(known) = self.types.get(name) {
            assert_eq!(
                known.names, names,
                "two protocol types are named {name}, which the check cannot tell apart"
            );
            return;
        }
        let ty = Ty {
            name: name.to_string(),
            is_enum,
            names,
        };
        self.types.insert(name.to_string(), ty);
        queue.push((name.to_string(), place));
    }
}

fn ty(name: &str) -> &'static Ty {
    PROTOCOL
        .types
        .get(name)
        .unwrap_or_else(|| panic!("the probe found no protocol type `{name}`"))
}

/// What `key`, a field or a variant of `owner`, holds.
fn held(owner: &str, key: &str) -> &'static Held {
    &PROTOCOL.holds[&format!("{owner}.{key}")]
}

/// The type a field or a variant holds, through any map.
fn held_type(owner: &str, key: &str) -> Option<&'static Ty> {
    let mut inner = held(owner, key);
    loop {
        match inner {
            Held::Plain => return None,
            Held::Type(name) => return Some(ty(name)),
            Held::Map(values) => inner = values,
        }
    }
}

/// Every name a type and the types it holds have.
fn names_within(ty: &Ty) -> BTreeSet<&'static str> {
    let mut names: BTreeSet<&str> = ty.names.iter().copied().collect();
    for name in ty.names {
        if let Some(inner) = held_type(&ty.name, name) {
            names.extend(names_within(inner));
        }
    }
    names
}

/// Every field and variant name of the protocol.
fn protocol_names() -> BTreeSet<&'static str> {
    PROTOCOL
        .types
        .values()
        .flat_map(|ty| ty.names.iter().copied())
        .collect()
}

fn is_field(name: &str) -> bool {
    PROTOCOL
        .types
        .values()
        .any(|ty| !ty.is_enum && ty.has(name))
}

/// What the probe learns of today's protocol, by facts a new field leaves
/// alone.
#[test]
fn the_probe_sees_through_every_kind_of_type() {
    let holds = |key: &str| PROTOCOL.holds.get(key);
    let type_of = |key: &str| match holds(key) {
        Some(Held::Type(name)) => Some(name.as_str()),
        _ => None,
    };
    assert_eq!(
        ty("Reply").names,
        ["Ok", "Err"],
        "serde writes a Result as an enum of Ok and Err"
    );
    assert_eq!(
        type_of("Reply.Ok"),
        Some("Response"),
        "a variant that holds one value leads to its type"
    );
    assert!(
        ty("Response::Cursor").has("canvas"),
        "a struct variant gives its fields, also one left out when empty"
    );
    assert_eq!(
        type_of("Request::Screenshot.target"),
        Some("ScreenshotTarget"),
        "a field of a struct variant leads to its type"
    );
    assert_eq!(
        type_of("StateInfo.windows"),
        Some("WindowInfo"),
        "a list leads to the type of its entries"
    );
    assert_eq!(
        holds("Response.Bookmarks"),
        Some(&Held::Map(Box::new(Held::Plain))),
        "a map is told apart from a struct"
    );
    assert_eq!(
        holds("Request.Focus"),
        Some(&Held::Plain),
        "an untagged enum is a plain value"
    );
    assert_eq!(
        holds("Request.Cursor"),
        Some(&Held::Plain),
        "a unit variant holds nothing"
    );
}

#[derive(serde::Deserialize)]
#[allow(dead_code)]
struct Spot {
    x: f64,
}

#[test]
fn the_probe_reads_maps_with_number_keys_and_names_what_it_cannot_see_into() {
    assert!(
        matches!(
            probe::<BTreeMap<u64, Spot>>(&[]),
            Shape::Map(values) if matches!(*values, Shape::Struct("Spot", ["x"]))
        ),
        "a map with number keys leads to the type of its values"
    );
    assert!(
        matches!(probe::<WindowSelector>(&[]), Shape::Error(err) if is_untagged(&err)),
        "an untagged enum in UNTAGGED is named by serde's error"
    );
    assert!(
        matches!(probe::<Value>(&[]), Shape::Error(err) if !is_untagged(&err)),
        "a type that takes whatever it is given is no plain value"
    );
}

/// Each key of `value` that its type at that place has no field or variant
/// for. serde skips an unknown key in silence, so only this finds a misspelt
/// one.
fn unknown_keys(holds: &Held, value: &Value, problems: &mut Vec<String>) {
    let ty = match (holds, value) {
        (_, Value::Null) | (Held::Plain, _) => return,
        (_, Value::Array(items)) => {
            for item in items {
                unknown_keys(holds, item, problems);
            }
            return;
        }
        (Held::Map(values), Value::Object(map)) => {
            for value in map.values() {
                unknown_keys(values, value, problems);
            }
            return;
        }
        (Held::Map(_), other) => {
            problems.push(format!("a map is not written `{other}`"));
            return;
        }
        (Held::Type(name), _) => ty(name),
    };
    match value {
        Value::Object(map) if !ty.is_enum => {
            for (key, inner) in map {
                if ty.has(key) {
                    unknown_keys(held(&ty.name, key), inner, problems);
                } else {
                    problems.push(format!(
                        "`{key}` is no field of {} (it has {})",
                        ty.name,
                        ty.names.join(", ")
                    ));
                }
            }
        }
        Value::String(name) if ty.is_enum => {
            if !ty.has(name) {
                problems.push(format!(
                    "`\"{name}\"` is no variant of {} (it has {})",
                    ty.name,
                    ty.names.join(", ")
                ));
            }
        }
        Value::Object(map) if map.len() == 1 => {
            let (name, inner) = map.iter().next().unwrap();
            if ty.has(name) {
                unknown_keys(held(&ty.name, name), inner, problems);
            } else {
                problems.push(format!(
                    "`{name}` is no variant of {} (it has {})",
                    ty.name,
                    ty.names.join(", ")
                ));
            }
        }
        other => problems.push(format!("a {} is not written `{other}`", ty.name)),
    }
}

const PROTOCOL_PAGE: &str = "docs/ipc-protocol.md";
const IPC_PAGE: &str = "docs/ipc.md";
const CLI_PAGE: &str = "docs/cli.md";

/// What to change for a problem on `page`. cli.md is generated: its shell
/// blocks come from `EXAMPLES`, its other text from the doc comments.
fn fix(page: &str, in_shell_block: bool) -> String {
    const REGENERATE: &str = "then regenerate docs/cli.md: UPDATE_CLI_DOCS=1 cargo test --bin driftwm docs_cli_md_is_up_to_date";
    match (page, in_shell_block) {
        (CLI_PAGE, true) => format!("fix EXAMPLES in src/tests/cli_docs.rs, {REGENERATE}"),
        (CLI_PAGE, false) => {
            format!("fix the doc comment in src/main.rs or src/ipc/client.rs, {REGENERATE}")
        }
        _ => "fix the page".to_string(),
    }
}

/// What a JSON example on a page is, by its top-level name.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Request,
    Target,
    Reply,
    /// A reply's payload without its `Ok`, in running text.
    Response,
    Event,
}

impl Kind {
    fn held(self) -> Held {
        Held::Type(
            match self {
                Kind::Request => "Request",
                Kind::Target => "ScreenshotTarget",
                Kind::Reply => "Reply",
                Kind::Response => "Response",
                Kind::Event => "Event",
            }
            .to_string(),
        )
    }
}

/// Where on a page an example stands.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Source {
    /// A code span in a table cell.
    Table,
    /// The text of an `echo '...' | socat` in a shell block.
    Echo,
    /// A block whose language starts with `json`.
    Fence,
    /// A code span in running text.
    Prose,
}

/// The name a request, reply or event goes by: a bare string, or the one key
/// of an object.
fn top_name(value: &Value) -> Option<&str> {
    match value {
        Value::String(name) => Some(name),
        Value::Object(map) if map.len() == 1 => map.keys().next().map(String::as_str),
        _ => None,
    }
}

/// A string is a request or a target when it names a unit variant, and plain
/// text otherwise. An object is a reply, an event or a target by its key, and a
/// request in every other case, so a misspelt one fails as a request.
fn kind_of(value: &Value) -> Option<Kind> {
    let is = |t: &str| top_name(value).is_some_and(|name| ty(t).has(name));
    match value {
        Value::String(_) if is("Request") => Some(Kind::Request),
        Value::String(_) if is("ScreenshotTarget") => Some(Kind::Target),
        Value::Object(_) if is("Reply") => Some(Kind::Reply),
        Value::Object(map) if is("Event") && map.values().all(Value::is_object) => {
            Some(Kind::Event)
        }
        Value::Object(_) if is("ScreenshotTarget") => Some(Kind::Target),
        Value::Object(_) => Some(Kind::Request),
        _ => None,
    }
}

/// Whether `value` deserializes as what `kind` stands for and has no key its
/// type lacks. A shape, see [`complete`], is read for its keys only.
fn reads_clean_as(kind: Kind, value: &Value, shape: bool) -> bool {
    let parses = shape
        || match kind {
            Kind::Request => serde_json::from_value::<Request>(value.clone()).is_ok(),
            _ => serde_json::from_value::<Response>(value.clone()).is_ok(),
        };
    let mut unknown = Vec::new();
    unknown_keys(&kind.held(), value, &mut unknown);
    parses && unknown.is_empty()
}

/// What an object in running text is. One whose key names a response is a
/// response when it reads clean as one and not as a request, such as
/// `{"Focused":null}`, `{"Pin":true}` or `{"Bookmark":{"x":500.0,"y":300.0}}`,
/// and a request otherwise, so a misspelt one fails as a request. One that
/// names nothing is a part of one when its keys are fields, such as
/// `{"window":5}`, and a misspelt request or reply otherwise.
fn prose_kind(
    map: &Map<String, Value>,
    value: &Value,
    shape: bool,
) -> Result<Option<Kind>, String> {
    let name = top_name(value).unwrap_or_default();
    let is = |t: &str| ty(t).has(name);
    let kind = kind_of(value);
    if kind == Some(Kind::Request)
        && is("Response")
        && reads_clean_as(Kind::Response, value, shape)
        && !reads_clean_as(Kind::Request, value, shape)
    {
        Ok(Some(Kind::Response))
    } else if ["Request", "Reply", "Event", "ScreenshotTarget"]
        .into_iter()
        .any(is)
    {
        Ok(kind)
    } else if map.keys().all(|key| is_field(key)) {
        Ok(None)
    } else {
        Err("names a request or reply the code does not have".to_string())
    }
}

#[test]
fn running_text_shows_a_response_only_where_it_reads_as_no_request() {
    let kind = |text: &str| {
        let value: Value = serde_json::from_str(text).unwrap();
        prose_kind(value.as_object().unwrap(), &value, false)
    };
    assert_eq!(
        kind(r#"{"Bookmark":{"x":500.0,"y":300.0}}"#),
        Ok(Some(Kind::Response))
    );
    assert_eq!(kind(r#"{"Pin":true}"#), Ok(Some(Kind::Response)));
    assert_eq!(kind(r#"{"Layout":{"shrt":true}}"#), Ok(Some(Kind::Request)));
    assert_eq!(
        kind(r#"{"Screenshot":{"targt":"All","scale":1.0,"path":"/a.png"}}"#),
        Ok(Some(Kind::Request))
    );
}

/// A string that reads like the name of a variant, such as `"Fill"`.
fn reads_like_a_variant(name: &str) -> bool {
    static VARIANT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z][A-Za-z]*$").unwrap());
    VARIANT.is_match(name)
}

fn is_variant(name: &str) -> bool {
    PROTOCOL.types.values().any(|ty| ty.is_enum && ty.has(name))
}

/// What a value from `source` is, given what its place says, if anything.
/// `Ok(None)` leaves it out; an error is a value that cannot be what it
/// stands for.
fn classify(
    value: &Value,
    shape: bool,
    source: Source,
    place: Option<Kind>,
) -> Result<Option<Kind>, String> {
    match (value, source, place) {
        (_, Source::Echo, _) => Ok(Some(Kind::Request)),
        (Value::Object(_), _, Some(_)) if matches!(top_name(value), Some("Ok" | "Err")) => {
            Ok(Some(Kind::Reply))
        }
        (Value::Object(_), _, Some(Kind::Reply)) => Err(
            "is no reply: a reply, also a `--json` one, is `{\"Ok\":...}` or `{\"Err\":...}`"
                .to_string(),
        ),
        (Value::Object(_), _, Some(kind)) => Ok(Some(kind)),
        (Value::String(name), Source::Table | Source::Prose, _)
            if reads_like_a_variant(name) && !is_variant(name) =>
        {
            Err(
                "names a variant the code does not have: a quoted capitalised word reads as \
                 the name of a variant; a value goes inside its JSON, such as \
                 `{\"Focus\":\"Alacritty\"}`, or without quotes"
                    .to_string(),
            )
        }
        (Value::Object(map), Source::Prose, _) => prose_kind(map, value, shape),
        _ => Ok(kind_of(value)),
    }
}

/// What the place of an object on `page` says it is, where its name cannot:
/// on cli.md a reply, but an event in the `subscribe` section; in a block of
/// the Responses section of ipc-protocol.md a reply, of its Events section an
/// event. An `Ok` or an `Err` is a reply in any place.
fn kind_by_place(page: &str, md: &str) -> impl Fn(usize, Source) -> Option<Kind> {
    let cli = page == CLI_PAGE;
    let blocks = page == PROTOCOL_PAGE;
    let subscribe = cli.then(|| section(page, md, "`driftwm msg subscribe`"));
    let responses = blocks.then(|| section(page, md, "Responses"));
    let events = blocks.then(|| section(page, md, "Events"));
    let within =
        |range: &Option<Range<usize>>, line| range.as_ref().is_some_and(|r| r.contains(&line));
    move |line, source| match source {
        _ if within(&subscribe, line) => Some(Kind::Event),
        _ if cli => Some(Kind::Reply),
        Source::Fence if within(&responses, line) => Some(Kind::Reply),
        Source::Fence if within(&events, line) => Some(Kind::Event),
        _ => None,
    }
}

/// The rule for abridgements: `[..]` and `[...]` stand for an empty list, so
/// the example still deserializes; `{..}` and `{...}` make it a shape, `{}`,
/// read for its keys only. Whether it is a shape comes back too.
fn complete(text: &str) -> (String, bool) {
    let lists = text.replace("[...]", "[]").replace("[..]", "[]");
    let completed = lists.replace("{...}", "{}").replace("{..}", "{}");
    let shape = completed != lists;
    (completed, shape)
}

/// A shape with a `<placeholder>` or a `...` for a value, such as
/// `{"Ok": <response>}` or `{"Err":...}`: not an example.
fn is_template(completed: &str) -> bool {
    static TEMPLATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<[\w -]+>|:\s*\.\.\.\s*[,}\]]").unwrap());
    TEMPLATE.is_match(completed)
}

/// The line without its `//` comment, outside JSON strings.
fn strip_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    for (at, c) in line.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '/' if !in_string && line[at..].starts_with("//") => return &line[..at],
            _ => {}
        }
    }
    line
}

#[test]
fn abridgements_and_comments_are_completed_by_the_rule() {
    assert_eq!(
        complete(r#"{"a":[..],"b":[...]}"#),
        (r#"{"a":[],"b":[]}"#.to_string(), false)
    );
    assert_eq!(
        complete(r#"{"c":{..},"d":{...}}"#),
        (r#"{"c":{},"d":{}}"#.to_string(), true)
    );
    assert_eq!(
        strip_comment(r#"{"url":"a//b"}   // a note"#),
        r#"{"url":"a//b"}   "#
    );
    assert!(is_template(r#"{"Ok": <response>}"#));
    assert!(is_template(r#"{"Err":...}"#));
    assert!(!is_template(r#"{"Zoom":0.5..}"#));
}

/// A request, a target, a reply or an event as a page shows it.
struct Example {
    page: &'static str,
    line: usize,
    /// As the page writes it.
    text: String,
    source: Source,
    kind: Kind,
    /// With its abridgements completed.
    value: Value,
    /// Read for its keys only, see [`complete`].
    shape: bool,
}

/// Where a page shows `text`, for a message.
fn at(page: &str, line: usize, text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if text.chars().count() > 90 {
        format!("{}...", text.chars().take(90).collect::<String>())
    } else {
        text
    };
    format!("  {page}:{line}: `{text}`")
}

impl Example {
    fn at(&self) -> String {
        at(self.page, self.line, &self.text)
    }

    fn fix(&self) -> String {
        fix(self.page, self.source == Source::Echo)
    }
}

/// A JSON value on a page, before it is told what it is.
struct Found {
    line: usize,
    text: String,
    value: Value,
    shape: bool,
}

/// The values in JSON text whose first line is `first_line`, with `//`
/// comments stripped. A value that does not parse ends the text, and comes
/// back with its line as the second.
fn json_values(first_line: usize, body: &str) -> (Vec<Found>, Option<(usize, serde_json::Error)>) {
    let mut shape_lines = Vec::new();
    let mut lines = Vec::new();
    for line in body.lines() {
        let (completed, shape) = complete(strip_comment(line));
        shape_lines.push(shape);
        lines.push(completed);
    }
    let text = lines.join("\n");
    let line_at = |offset: usize| text[..offset].matches('\n').count();
    let mut found = Vec::new();
    let mut stream = serde_json::Deserializer::from_str(&text).into_iter::<Value>();
    loop {
        let before = stream.byte_offset();
        let start = text.len() - text[before..].trim_start().len();
        match stream.next() {
            None => return (found, None),
            Some(Ok(value)) => {
                let end = stream.byte_offset();
                let (first, last) = (line_at(start), line_at(end));
                found.push(Found {
                    line: first_line + first,
                    text: text[start..end].to_string(),
                    value,
                    shape: shape_lines[first..=last].contains(&true),
                });
            }
            Some(Err(err)) => return (found, Some((first_line + line_at(start), err))),
        }
    }
}

fn is_shell(lang: &str) -> bool {
    matches!(lang, "sh" | "bash" | "shell" | "console" | "")
}

/// The JSON examples of `page`: blocks whose language starts with `json`,
/// `echo '...' | socat` in shell blocks, and code spans. Every value an `echo`
/// sends is a request. A span in a table cell that starts with `{` or `"` is
/// JSON; in running text one that starts with `{"` or `"` is, and a string
/// that names no unit variant is plain text. What an object is comes from its
/// place where [`kind_by_place`] says, and from its name elsewhere. The second
/// list holds what should be JSON but is not.
fn json_examples(page: &'static str) -> (Vec<Example>, Vec<String>) {
    static ECHO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\becho\s+'([^']*)'\s*\|\s*socat\b").unwrap());
    let md = read(&repo().join(page));
    let mut found = Vec::new();
    let mut unreadable = Vec::new();
    for fence in fences(&md) {
        let mut take = |first_line: usize, body: &str, source: Source| {
            let (values, broken) = json_values(first_line, body);
            found.extend(values.into_iter().map(|value| (source, value)));
            if let Some((line, err)) = broken {
                unreadable.push(format!(
                    "  {page}:{line}: the JSON does not parse from here: {err}: {}",
                    fix(page, source == Source::Echo)
                ));
            }
        };
        if fence.lang.starts_with("json") {
            take(fence.line, &fence.body, Source::Fence);
        } else if is_shell(&fence.lang) {
            for caps in ECHO.captures_iter(&fence.body) {
                let offset = caps.get(0).unwrap().start();
                let line = fence.line + fence.body[..offset].matches('\n').count();
                take(line, &caps[1], Source::Echo);
            }
        }
    }
    let table_lines: BTreeSet<usize> = table_rows(&md).into_iter().map(|(line, _)| line).collect();
    for span in inline_spans(&md) {
        let (line, text) = (span.line, span.text);
        let source = if table_lines.contains(&line) {
            Source::Table
        } else {
            Source::Prose
        };
        let json = match source {
            Source::Table => text.starts_with(['{', '"']),
            _ => text.starts_with("{\"") || text.starts_with('"'),
        };
        if !json {
            continue;
        }
        let (completed, shape) = complete(&text);
        match serde_json::from_str::<Value>(&completed) {
            Ok(value) => found.push((
                source,
                Found {
                    line,
                    text,
                    value,
                    shape,
                },
            )),
            Err(_) if text.starts_with('"') || is_template(&completed) => {}
            Err(err) => unreadable.push(format!(
                "{}\n      looks like JSON but does not parse: {err}: {}",
                at(page, line, &text),
                fix(page, false)
            )),
        }
    }
    let by_place = kind_by_place(page, &md);
    let mut examples = Vec::new();
    for (source, found) in found {
        match classify(
            &found.value,
            found.shape,
            source,
            by_place(found.line, source),
        ) {
            Ok(Some(kind)) => examples.push(Example {
                page,
                line: found.line,
                text: found.text,
                source,
                kind,
                value: found.value,
                shape: found.shape,
            }),
            Ok(None) => {}
            Err(why) => unreadable.push(format!(
                "{}\n      {why}: {}",
                at(page, found.line, &found.text),
                fix(page, source == Source::Echo)
            )),
        }
    }
    (examples, unreadable)
}

fn the_table(page: &str, md: &str, header: &str) -> Table {
    let mut found: Vec<Table> = tables(md)
        .into_iter()
        .filter(|t| t.header.first().is_some_and(|h| h == header))
        .collect();
    assert!(
        found.len() == 1,
        "{page} has {} tables headed `{header}`, the test reads exactly one: \
         rename the header back, or the test's name for it",
        found.len()
    );
    found.remove(0)
}

/// The lines, counted from 1, of the section under the heading `title`.
fn section(page: &str, md: &str, title: &str) -> Range<usize> {
    let all = headings(md);
    let at = all
        .iter()
        .position(|h| h.text == title)
        .unwrap_or_else(|| panic!("{page} has no heading `{title}`, which the test reads"));
    let end = all[at + 1..]
        .iter()
        .find(|h| h.level <= all[at].level)
        .map_or(usize::MAX, |h| h.line + 1);
    all[at].line + 1..end
}

fn cell_spans(cell: Option<&String>) -> Vec<String> {
    cell.map(|cell| inline_spans(cell).into_iter().map(|s| s.text).collect())
        .unwrap_or_default()
}

fn report(problems: &[String], what: &str) {
    assert!(
        problems.is_empty(),
        "{} problem(s) with {what}:\n{}",
        problems.len(),
        problems.join("\n")
    );
}

/// Each count reaches its minimum, about three quarters of what the pages had
/// when it was set, so an extractor that stops finding things fails.
fn at_least(found: &BTreeMap<&str, usize>, minimums: &[(&str, usize)]) {
    let short: Vec<String> = minimums
        .iter()
        .filter_map(|(what, minimum)| {
            let n = found.get(what).copied().unwrap_or_default();
            (n < *minimum).then(|| format!("  {n} {what}, at least {minimum} expected"))
        })
        .collect();
    assert!(
        short.is_empty(),
        "too few found:\n{}\nThe extractor is broken or, if the pages really lost examples, lower \
         the minimum here, in src/tests/ipc_docs.rs",
        short.join("\n")
    );
}

/// The request table of docs/ipc-protocol.md shows every request and every
/// screenshot target the code has, and no other: by the top-level name of the
/// JSON in its second column, as the first holds labels. Each span there that
/// starts with `{` or `"` parses. The replies on the page show every response,
/// and its Events section every event.
#[test]
fn the_protocol_page_names_every_request_target_response_and_event() {
    let md = read(&repo().join(PROTOCOL_PAGE));
    let table = the_table(PROTOCOL_PAGE, &md, "Request");
    let mut problems = Vec::new();
    let mut counts = BTreeMap::new();
    let mut shown: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (line, cells) in &table.rows {
        for text in cell_spans(cells.get(1)) {
            if !text.starts_with(['{', '"']) {
                continue;
            }
            *counts.entry("JSON spans in the request table").or_default() += 1;
            let (completed, _) = complete(&text);
            let value = match serde_json::from_str::<Value>(&completed) {
                Ok(value) => value,
                Err(_) if is_template(&completed) => continue,
                Err(err) => {
                    problems.push(format!(
                        "  {PROTOCOL_PAGE}:{line}: `{text}` does not parse as JSON: {err}"
                    ));
                    continue;
                }
            };
            let name = top_name(&value).unwrap_or_default();
            match ["Request", "ScreenshotTarget"]
                .into_iter()
                .find(|t| ty(t).has(name))
            {
                Some(t) => {
                    shown.entry(t).or_default().insert(name.to_string());
                }
                None => problems.push(format!(
                    "  {PROTOCOL_PAGE}:{line}: `{text}` shows a request the code does not have: \
                     fix the name (requests: {})",
                    ty("Request").names.join(", ")
                )),
            }
        }
    }

    // The requests test reports what does not read.
    let (examples, unreadable) = json_examples(PROTOCOL_PAGE);
    let all_read = unreadable.is_empty();
    for example in examples.iter().filter(|e| e.kind == Kind::Reply) {
        let Some(response) = example.value.get("Ok") else {
            continue;
        };
        *counts.entry("replies").or_default() += 1;
        let name = top_name(response).unwrap_or_default();
        if ty("Response").has(name) {
            shown
                .entry("Response")
                .or_default()
                .insert(name.to_string());
        } else {
            problems.push(format!(
                "{}\n      shows a reply the code does not have: fix the name (responses: {})",
                example.at(),
                ty("Response").names.join(", ")
            ));
        }
    }

    let events = section(PROTOCOL_PAGE, &md, "Events");
    for example in examples
        .iter()
        .filter(|e| e.kind == Kind::Event && e.source == Source::Fence && events.contains(&e.line))
    {
        *counts.entry("events in the Events section").or_default() += 1;
        let name = top_name(&example.value).unwrap_or_default();
        if ty("Event").has(name) {
            shown.entry("Event").or_default().insert(name.to_string());
        } else {
            problems.push(format!(
                "{}\n      shows an event the code does not have: fix the name (events: {})",
                example.at(),
                ty("Event").names.join(", ")
            ));
        }
    }

    for (t, place) in [
        ("Request", "a row of the request table"),
        (
            "ScreenshotTarget",
            "the screenshot targets of the request table",
        ),
        ("Response", "an example under Responses"),
        ("Event", "an example under Events"),
    ] {
        // A block that breaks hides the examples after the break: its error is
        // the problem then.
        if !all_read && matches!(t, "Response" | "Event") {
            continue;
        }
        for name in ty(t).names {
            if !shown.get(t).is_some_and(|s| s.contains(*name)) {
                problems.push(format!(
                    "  the code has the {t} `{name}`, which {PROTOCOL_PAGE} does not show: add it to {place}"
                ));
            }
        }
    }
    report(&problems, &format!("the names on {PROTOCOL_PAGE}"));
    at_least(
        &counts,
        &[
            ("JSON spans in the request table", 33),
            ("replies", 13),
            ("events in the Events section", 1),
        ],
    );
}

/// Requests the pages call wrong. Each must fail to deserialize and stand on a
/// page. When the code takes one, fix the sentence on the page and drop it here.
const WRONG_REQUESTS: &[&str] = &[r#"{"Layout":{}}"#];

/// Every request on docs/ipc-protocol.md and docs/ipc.md (table cells, code
/// spans, `echo` in shell blocks) deserializes as a `Request`, a screenshot
/// target as a `ScreenshotTarget`, names no key its type lacks, and the
/// payload of an `Action` is an action the config parser takes.
#[test]
fn every_request_on_the_ipc_pages_is_one_the_code_takes() {
    let wrong: Vec<Value> = WRONG_REQUESTS
        .iter()
        .map(|w| serde_json::from_str(w).unwrap())
        .collect();
    let mut wrong_found = vec![false; wrong.len()];
    let mut problems = Vec::new();
    let mut counts = BTreeMap::new();
    for page in [PROTOCOL_PAGE, IPC_PAGE] {
        let (examples, unreadable) = json_examples(page);
        problems.extend(unreadable);
        for example in examples
            .iter()
            .filter(|e| matches!(e.kind, Kind::Request | Kind::Target))
        {
            let source = match example.source {
                Source::Table => "requests in table cells",
                Source::Echo => "requests in echo lines",
                Source::Fence => "requests in json blocks",
                Source::Prose => "requests in running text",
            };
            *counts.entry(source).or_default() += 1;
            let at = example.at();
            let parsed = match example.kind {
                Kind::Request => serde_json::from_value::<Request>(example.value.clone()).map(Some),
                _ => {
                    serde_json::from_value::<ScreenshotTarget>(example.value.clone()).map(|_| None)
                }
            };
            if let Some(i) = wrong.iter().position(|w| *w == example.value) {
                wrong_found[i] = true;
                if parsed.is_ok() {
                    problems.push(format!(
                        "{at}\n      the page calls this request wrong, but the code takes it: \
                         fix the sentence, and drop it from WRONG_REQUESTS"
                    ));
                }
                continue;
            }
            if !example.shape {
                match parsed {
                    Err(err) => {
                        problems.push(format!(
                            "{at}\n      the page shows a request the code does not take: {err}"
                        ));
                        continue;
                    }
                    Ok(Some(Request::Action(spec))) => {
                        if let Err(err) = driftwm::config::parse_action(&spec) {
                            problems.push(format!("{at}\n      `{spec}` is not an action: {err}"));
                        }
                    }
                    Ok(_) => {}
                }
            }
            let mut unknown = Vec::new();
            unknown_keys(&example.kind.held(), &example.value, &mut unknown);
            problems.extend(
                unknown
                    .iter()
                    .map(|u| format!("{at}\n      {u}: {}", example.fix())),
            );
        }
    }
    for (request, found) in WRONG_REQUESTS.iter().zip(wrong_found) {
        if !found {
            problems.push(format!(
                "  WRONG_REQUESTS in src/tests/ipc_docs.rs has `{request}`, which no IPC page \
                 shows: drop it"
            ));
        }
    }
    report(&problems, "the requests on the IPC pages");
    at_least(
        &counts,
        &[
            ("requests in table cells", 33),
            ("requests in echo lines", 1),
            ("requests in running text", 3),
        ],
    );
}

fn default_bindings() -> Value {
    let mut f = Fixture::new();
    match dispatch(Request::Bindings, f.state()) {
        Ok(Response::Bindings(info)) => serde_json::to_value(info).unwrap(),
        other => panic!("expected a Bindings reply, got {other:?}"),
    }
}

/// Every reply, response and event on docs/ipc-protocol.md, docs/ipc.md and
/// among the `--json` replies of docs/cli.md (from the doc comments in
/// `src/main.rs` and `src/ipc/client.rs`) deserializes as its type, and has no
/// key its type lacks at that place; one abridged to a shape, see [`complete`], is
/// read for its keys only. Each binding a bindings example shows is in the
/// reply on the default config.
#[test]
fn every_reply_and_event_on_the_ipc_pages_reads_as_its_type() {
    let defaults = default_bindings();
    let mut problems = Vec::new();
    let mut counts = BTreeMap::new();
    for page in [PROTOCOL_PAGE, IPC_PAGE, CLI_PAGE] {
        let (examples, unreadable) = json_examples(page);
        // The requests test reports what does not read on its pages.
        if page == CLI_PAGE {
            problems.extend(unreadable);
        }
        for example in examples
            .iter()
            .filter(|e| matches!(e.kind, Kind::Reply | Kind::Response | Kind::Event))
        {
            let what = match (example.kind, page) {
                (Kind::Event, _) => "events",
                (_, PROTOCOL_PAGE) => "replies on docs/ipc-protocol.md",
                (_, CLI_PAGE) => "replies on docs/cli.md",
                _ => "replies on docs/ipc.md",
            };
            *counts.entry(what).or_default() += 1;
            if example.source == Source::Fence {
                *counts.entry("examples in json blocks").or_default() += 1;
            }
            let at = example.at();
            let fix = example.fix();
            if !example.shape {
                let value = example.value.clone();
                let parsed = match example.kind {
                    Kind::Reply => serde_json::from_value::<Reply>(value).map(drop),
                    Kind::Response => serde_json::from_value::<Response>(value).map(drop),
                    _ => serde_json::from_value::<Event>(value).map(drop),
                };
                if let Err(err) = parsed {
                    problems.push(format!(
                        "{at}\n      does not deserialize as {:?}: {err}: {fix}",
                        example.kind
                    ));
                    continue;
                }
            }
            let mut unknown = Vec::new();
            unknown_keys(&example.kind.held(), &example.value, &mut unknown);
            problems.extend(unknown.iter().map(|u| format!("{at}\n      {u}: {fix}")));

            if let Some(Value::Object(shown)) = example.value.pointer("/Ok/Bindings") {
                for (key, value) in shown {
                    let default = &defaults[key];
                    let not_default: Vec<&Value> = match value {
                        Value::Array(entries) => entries
                            .iter()
                            .filter(|e| !default.as_array().is_some_and(|d| d.contains(e)))
                            .collect(),
                        value if value != default => vec![value],
                        _ => Vec::new(),
                    };
                    for value in not_default {
                        problems.push(format!(
                            "{at}\n      `{key}` shows {value}, which the reply on the default \
                             config does not have: show one it has; {fix}"
                        ));
                    }
                }
            }
        }
    }
    report(&problems, "the replies and events on the IPC pages");
    at_least(
        &counts,
        &[
            ("replies on docs/ipc-protocol.md", 15),
            ("replies on docs/cli.md", 18),
            ("events", 1),
            ("examples in json blocks", 14),
        ],
    );
}

/// A table on docs/ipc-protocol.md whose first column names the fields of a
/// type: (its first header cell, the type, the fields another table has).
const FIELD_TABLES: &[(&str, &str, &[&str])] = &[
    ("In `windows`", "WindowInfo", &[]),
    ("Beside `windows`", "StateInfo", &["windows"]),
];

/// The names in backticks in the first column of each table in
/// `FIELD_TABLES` are the fields of its type. A row whose fields hold a type
/// names in its second cell every field and variant of that type, and of the
/// types it holds, so a new field anywhere fails until the page has it. Of the
/// other names in backticks there, quotes trimmed, none is one those types
/// lack; values such as `null` and the row's own fields are no such names.
#[test]
fn the_field_tables_list_every_field_of_the_state() {
    let md = read(&repo().join(PROTOCOL_PAGE));
    let mut problems = Vec::new();
    let mut counts = BTreeMap::new();
    for (header, type_name, elsewhere) in FIELD_TABLES {
        let t = ty(type_name);
        let table = the_table(PROTOCOL_PAGE, &md, header);
        let mut on_page = BTreeSet::new();
        for (line, cells) in &table.rows {
            let first = cell_spans(cells.first());
            let second: BTreeSet<String> = cell_spans(cells.get(1))
                .iter()
                .map(|s| s.trim_matches('"').to_string())
                .collect();
            let mut within = BTreeSet::new();
            let mut held = Vec::new();
            for name in first.clone() {
                *counts.entry("fields in the field tables").or_default() += 1;
                if !t.has(&name) {
                    problems.push(format!(
                        "  {PROTOCOL_PAGE}:{line}: the table \"{header}\" lists `{name}`, which \
                         {type_name} does not have: drop the row or fix the name"
                    ));
                    continue;
                }
                if let Some(holds) = held_type(type_name, &name) {
                    let names = names_within(holds);
                    for inner in &names {
                        if !second.contains(*inner) {
                            problems.push(format!(
                                "  {PROTOCOL_PAGE}:{line}: the row for `{name}` does not name \
                                 `{inner}` of {}: add it to the row",
                                holds.name
                            ));
                        }
                    }
                    within.extend(names);
                    held.push(holds.name.as_str());
                }
                on_page.insert(name);
            }
            if held.is_empty() {
                continue;
            }
            let names = second.iter().filter(|name| {
                is_identifier(name)
                    && !["null", "true", "false"].contains(&name.as_str())
                    && !first.contains(name)
            });
            for name in names {
                if !within.contains(name.as_str()) {
                    problems.push(format!(
                        "  {PROTOCOL_PAGE}:{line}: the row names `{name}`, which {} does not \
                         have: drop it or fix the name",
                        held.join(" or ")
                    ));
                }
            }
        }
        for field in t.names {
            if !on_page.contains(*field) && !elsewhere.contains(field) {
                problems.push(format!(
                    "  the table \"{header}\" on {PROTOCOL_PAGE} does not list `{field}`, a field \
                     of {type_name}: add a row for it"
                ));
            }
        }
    }
    report(&problems, &format!("the field tables of {PROTOCOL_PAGE}"));
    at_least(&counts, &[("fields in the field tables", 17)]);
}

fn is_identifier(text: &str) -> bool {
    static IDENTIFIER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
    IDENTIFIER.is_match(text)
}

const WIDGET_ON_CANVAS: &str = "[[window_rules]]\napp_id = \"widget\"\nposition = [0, 0]\n";

/// A line for each branch of the state-file writer that a state can lack.
const STATE_FILE_BRANCHES: &[&str] = &[
    "saved_x",
    "windows",
    "layers",
    "canvas_layers",
    "outputs.<name>.fullscreen",
    "outputs.<name>.pinned",
];

/// The lines of a state file written with every branch of the writer taken: a
/// window on the canvas, a pinned and a fullscreen one, a panel, a layer on the
/// canvas, and a view `home-toggle` goes back to. An output's name in a key is
/// `<name>`, as the page writes it.
fn state_file_with_every_key() -> Vec<(String, String)> {
    let mut f = Fixture::with_config(config(WIDGET_ON_CANVAS));
    // The writer's camera baseline outlives the scenario by design.
    f.skip_baseline_check();
    let first = f.add_output(1, (1920, 1080));
    let second = f.add_output(2, (1280, 720));
    let id = f.add_client();
    // The client learns the outputs' names.
    f.roundtrip(id);

    map_window(&mut f, id, "on-canvas", (400, 300));

    map_window(&mut f, id, "pinned", (300, 200));
    let pinned = window_by_app_id(&mut f, "pinned").unwrap();
    let pinned_id = f.state().stage.id_of(&pinned).unwrap().0;
    let pin = Request::Pin {
        window: Some(WindowSelector::Id(pinned_id)),
        value: Some(true),
    };
    assert_eq!(
        dispatch(pin, f.state()),
        Ok(Response::Pin(true)),
        "test setup bug: the window pins"
    );

    let surface = map_window(&mut f, id, "fullscreen", (800, 600));
    let fullscreen = window_by_app_id(&mut f, "fullscreen").unwrap();
    f.state().enter_fullscreen(&fullscreen, Some(second));
    f.double_roundtrip(id);
    adopt_last_configure(&mut f, id, &surface);
    tick_until_settled(&mut f);

    map_top_panel(&mut f, id, 30);
    let widget = create_layer_for(&mut f, id, &first, "widget");
    commit(&mut f, id, &widget);
    show(&mut f, id, &widget);

    assert_eq!(
        f.state().active_output(),
        Some(first),
        "test setup bug: the home toggle runs on the first output"
    );
    park_view(&mut f, Point::from((-5000.0, 7000.0)), 1.0);
    f.state().execute_action(&Action::HomeToggle);
    settle(&mut f);

    let dir = TempDir::new();
    f.state().state_file.dir = Some(dir.path().to_path_buf());
    f.state().state_file.last_write = Instant::now() - Duration::from_secs(1);
    f.state().write_state_file_if_dirty();
    let content = std::fs::read_to_string(dir.path().join("state")).expect("the state file");
    f.state().remove_state_file();

    let outputs: Vec<String> = f.state().space.outputs().map(|o| o.name()).collect();
    content
        .lines()
        .map(|line| {
            let (key, value) = line.split_once('=').expect("a key=value line");
            let per_output = key.strip_prefix("outputs.").and_then(|rest| {
                outputs
                    .iter()
                    .find_map(|name| rest.strip_prefix(&format!("{name}.")))
            });
            let key = match per_output {
                Some(rest) => format!("outputs.<name>.{rest}"),
                None => key.to_string(),
            };
            (key, value.to_string())
        })
        .collect()
}

/// The keys of the state-file table, by their row's line, with the names in
/// backticks in the row's second cell. A cell can hold several keys, and one
/// that starts with `.` goes on from the first key of its cell up to its last
/// dot: `outputs.<name>.camera_x`, `.zoom` holds `outputs.<name>.zoom`.
fn state_file_table() -> BTreeMap<String, (usize, BTreeSet<String>)> {
    let md = read(&repo().join(PROTOCOL_PAGE));
    let mut keys = BTreeMap::new();
    for (line, cells) in the_table(PROTOCOL_PAGE, &md, "Key").rows {
        let names: BTreeSet<String> = cell_spans(cells.get(1)).into_iter().collect();
        let spans = cell_spans(cells.first());
        let stem = spans
            .first()
            .and_then(|first| first.rfind('.').map(|dot| &first[..dot]))
            .unwrap_or_default();
        for span in &spans {
            let key = match span.strip_prefix('.') {
                Some(rest) => format!("{stem}.{rest}"),
                None => span.clone(),
            };
            keys.insert(key, (line, names.clone()));
        }
    }
    keys
}

/// The keys of the JSON objects in a state-file value: one object, or a list
/// of them. `None` for a value that is no such JSON.
fn json_keys(value: &str) -> Option<BTreeSet<String>> {
    let objects = match serde_json::from_str::<Value>(value).ok()? {
        Value::Object(object) => vec![object],
        Value::Array(items) => items
            .into_iter()
            .map(|item| match item {
                Value::Object(object) => Some(object),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?,
        _ => return None,
    };
    Some(
        objects
            .into_iter()
            .flat_map(|object| object.into_iter().map(|(key, _)| key))
            .collect(),
    )
}

/// The keys a state file has, with every branch of the writer taken, are the
/// keys in the first column of the state-file table on docs/ipc-protocol.md.
/// Where a row names the keys of a JSON value in its second cell, they are the
/// keys the file's JSON has.
#[test]
fn the_state_file_table_lists_every_key_the_writer_writes() {
    let written = state_file_with_every_key();
    let written_keys: BTreeSet<&str> = written.iter().map(|(key, _)| key.as_str()).collect();
    let lost: Vec<&str> = STATE_FILE_BRANCHES
        .iter()
        .copied()
        .filter(|branch| !written_keys.contains(branch))
        .collect();
    assert!(
        lost.is_empty(),
        "the scenario no longer reaches the branch of the writer that writes {}: fix the test \
         setup in state_file_with_every_key",
        lost.join(", ")
    );

    let listed = state_file_table();
    let mut problems = Vec::new();
    for (key, value) in &written {
        let Some((line, names)) = listed.get(key) else {
            problems.push(format!(
                "  the state file has `{key}`, which the state-file table on {PROTOCOL_PAGE} \
                 does not list: add a row for it"
            ));
            continue;
        };
        let Some(json) = json_keys(value).filter(|_| !names.is_empty()) else {
            continue;
        };
        for name in json.difference(names) {
            problems.push(format!(
                "  {PROTOCOL_PAGE}:{line}: the JSON of `{key}` has `{name}`, which the row \
                 does not name: add it"
            ));
        }
        for name in names.difference(&json) {
            problems.push(format!(
                "  {PROTOCOL_PAGE}:{line}: the row for `{key}` names `{name}`, which its JSON \
                 does not have: drop it or fix the name"
            ));
        }
    }
    for (key, (line, _)) in &listed {
        if !written_keys.contains(key.as_str()) {
            problems.push(format!(
                "  {PROTOCOL_PAGE}:{line}: the state-file table lists `{key}`, which the writer \
                 does not write: drop it or fix the name"
            ));
        }
    }
    report(&problems, "the state-file table");
    assert!(
        written_keys.len() >= 18 && listed.len() >= 18,
        "{} keys written and {} listed, 18 each expected: the extractor is broken, or the \
         scenario lost its branch",
        written_keys.len(),
        listed.len()
    );
}

/// The files in `extras/scripts`, in order.
fn scripts() -> Vec<PathBuf> {
    let mut scripts: Vec<PathBuf> = std::fs::read_dir(repo().join("extras/scripts"))
        .expect("read extras/scripts")
        .map(|entry| entry.expect("extras/scripts entry").path())
        .collect();
    scripts.sort();
    scripts
}

/// What a `jq` runs.
#[derive(Debug, PartialEq)]
enum Jq<'a> {
    Program(&'a str),
    /// `-f FILE` or `--from-file FILE`: a program the check does not read.
    FromFile,
    Missing,
}

/// Each `jq` in shell text that reads what `driftwm msg` prints: the offset of
/// its pipe, and what it runs. A `jq` fed by another command is left out.
fn jq_after_msg(text: &str) -> Vec<(usize, Jq<'_>)> {
    static PIPED_JQ: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\|(?:\s|\\\n)*\bjq\b").unwrap());
    PIPED_JQ
        .find_iter(text)
        .filter_map(|jq| {
            let line_start = logical_line_start(text, jq.start());
            let feeder = text[line_start..jq.start()].rsplit('|').next().unwrap();
            feeder
                .contains("driftwm msg")
                .then(|| (jq.start(), jq_program(&text[jq.end()..])))
        })
        .collect()
}

/// Where the command line around `at` starts, past lines that end in `\`.
fn logical_line_start(text: &str, at: usize) -> usize {
    let mut start = at;
    while let Some(newline) = text[..start].rfind('\n') {
        if !text[..newline].ends_with('\\') {
            return newline + 1;
        }
        start = newline;
    }
    0
}

/// The program among the arguments of a `jq`: the first word that is neither
/// an option nor the value of one.
fn jq_program(args: &str) -> Jq<'_> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:[ \t]|\\\n)*(?:'([^']*)'|"((?s:[^"\\]|\\.)*)"|([^\s|;&)<>#'"]+))"#)
            .unwrap()
    });
    let mut at = 0;
    let mut values = 0;
    while let Some(caps) = WORD.captures(&args[at..]) {
        at += caps.get(0).unwrap().end();
        let word = (1..=3).find_map(|i| caps.get(i)).unwrap().as_str();
        if values > 0 {
            values -= 1;
            continue;
        }
        match word {
            "--from-file" => return Jq::FromFile,
            cluster
                if !cluster.starts_with("--")
                    && cluster.starts_with('-')
                    && cluster.contains('f') =>
            {
                return Jq::FromFile;
            }
            "--arg" | "--argjson" | "--slurpfile" | "--rawfile" => values = 2,
            "--indent" | "-L" => values = 1,
            option if option.starts_with('-') => {}
            program => return Jq::Program(program),
        }
    }
    Jq::Missing
}

/// Every name a jq program reads: each `.name`, and each bare name in an
/// object such as `{app_id, title}`, which reads `.app_id` and `.title`.
/// String literals are skipped, but not the `\(...)` inside them, which is
/// code.
fn jq_names(program: &str) -> Vec<&str> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\.([A-Za-z_][A-Za-z0-9_]*)").unwrap());
    static BARE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*$").unwrap());
    let mut code = program.as_bytes().to_vec();
    // For each `\(` the program is in: the parentheses open in it.
    let mut interpolations: Vec<usize> = Vec::new();
    let mut in_string = false;
    let mut chars = program.char_indices();
    while let Some((at, c)) = chars.next() {
        if !in_string {
            match (c, interpolations.last_mut()) {
                ('"', _) => {
                    in_string = true;
                    code[at] = b' ';
                }
                ('(', Some(open)) => *open += 1,
                (')', Some(0)) => {
                    interpolations.pop();
                    in_string = true;
                    code[at] = b' ';
                }
                (')', Some(open)) => *open -= 1,
                _ => {}
            }
            continue;
        }
        let mut end = at + c.len_utf8();
        match c {
            '\\' => {
                if let Some((escaped_at, escaped)) = chars.next() {
                    end = escaped_at + escaped.len_utf8();
                    if escaped == '(' {
                        interpolations.push(0);
                        in_string = false;
                    }
                }
            }
            '"' => in_string = false,
            _ => {}
        }
        code[at..end].fill(b' ');
    }
    let code = String::from_utf8(code).expect("whole characters are blanked");
    let mut names: Vec<(usize, &str)> = NAME
        .captures_iter(&code)
        .map(|caps| caps.get(1).unwrap().range())
        .map(|range| (range.start, &program[range]))
        .collect();
    let mut open: Vec<(u8, usize)> = Vec::new();
    for (at, byte) in code.bytes().enumerate() {
        match byte {
            b'{' | b'(' | b'[' => open.push((byte, at + 1)),
            b',' | b'}' if open.last().is_some_and(|(o, _)| *o == b'{') => {
                let start = open.last().unwrap().1;
                if let Some(caps) = BARE.captures(&code[start..at]) {
                    let range = caps.get(1).unwrap().range();
                    names.push((
                        start + range.start,
                        &program[start + range.start..start + range.end],
                    ));
                }
                if byte == b'}' {
                    open.pop();
                } else {
                    open.last_mut().unwrap().1 = at + 1;
                }
            }
            b'}' | b')' | b']' => {
                open.pop();
            }
            _ => {}
        }
    }
    names.sort();
    names.into_iter().map(|(_, name)| name).collect()
}

#[test]
fn jq_programs_are_found_after_driftwm_msg_only() {
    assert_eq!(
        jq_names(
            r#".Ok.State as $s | "a.b \(.trigger) c.d" | $s.windows[] | "x\("y.z" + .action)""#
        ),
        ["Ok", "State", "trigger", "windows", "action"]
    );
    assert_eq!(
        jq_names(r#".windows[] | {app_id, title, "is": .is_focused, size: (.size | {w})}"#),
        ["windows", "app_id", "title", "is_focused", "size", "w"]
    );
    assert_eq!(jq_names(r#"{label: "\(.id)", app_id}"#), ["id", "app_id"]);
    let script = "driftwm msg --json subscribe \\\n  | jq --unbuffered --arg k v -r '.State.zoom'\n\
                  # needs jq\n\
                  swaymsg -t get_tree | jq '.nodes'\n\
                  driftwm msg --json state | jq .Ok.State.zoom\n\
                  driftwm msg --json state | jq -r -f state.jq\n\
                  driftwm msg --json state | jq -rf panel.jq\n\
                  driftwm msg --json state | jq -r\n";
    assert_eq!(
        jq_after_msg(script)
            .into_iter()
            .map(|(_, jq)| jq)
            .collect::<Vec<_>>(),
        [
            Jq::Program(".State.zoom"),
            Jq::Program(".Ok.State.zoom"),
            Jq::FromFile,
            Jq::FromFile,
            Jq::Missing
        ]
    );
}

/// Every `.name` in a `jq` program that reads what `driftwm msg` prints, on the
/// README, on the pages of docs/ (those of cli.md come from `EXAMPLES` in
/// `src/tests/cli_docs.rs`) and in `extras/scripts`, is a field or a variant of
/// a protocol type. The programs are read, not run.
#[test]
fn jq_programs_read_only_names_the_protocol_has() {
    let names = protocol_names();
    // (file, its line the text starts on, the text, what to change)
    let mut sources: Vec<(String, usize, String, String)> = Vec::new();
    for path in readme_and_docs() {
        let page = path.strip_prefix(repo()).unwrap().display().to_string();
        let md = read(&path);
        for fence in fences(&md) {
            if is_shell(&fence.lang) {
                sources.push((page.clone(), fence.line, fence.body, fix(&page, true)));
            }
        }
        for span in inline_spans(&md) {
            sources.push((page.clone(), span.line, span.text, fix(&page, false)));
        }
    }
    for path in scripts() {
        let script = path.strip_prefix(repo()).unwrap().display().to_string();
        sources.push((script, 1, read(&path), "fix the script".to_string()));
    }

    let mut problems = Vec::new();
    let mut counts = BTreeMap::new();
    for (source, first_line, text, fix) in &sources {
        for (offset, jq) in jq_after_msg(text) {
            let line = first_line + text[..offset].matches('\n').count();
            let program = match jq {
                Jq::Program(program) => program,
                Jq::FromFile => continue,
                Jq::Missing => {
                    problems.push(format!(
                        "  {source}:{line}: a jq reads what driftwm msg prints, but no program is \
                     found after its options: write one, or teach jq_program in \
                     src/tests/ipc_docs.rs the option before it"
                    ));
                    continue;
                }
            };
            *counts.entry("jq programs").or_default() += 1;
            for name in jq_names(program) {
                *counts.entry("names in jq programs").or_default() += 1;
                if !names.contains(name) {
                    problems.push(format!(
                        "  {source}:{line}: the jq program reads `.{name}`, which no protocol \
                         type has: {fix}"
                    ));
                }
            }
        }
    }
    report(&problems, "the jq programs");
    at_least(&counts, &[("jq programs", 4), ("names in jq programs", 26)]);
}

/// Keys the scripts look up in things other than protocol JSON: the
/// environment, and the memo file of driftwm-summon.
const OTHER_KEYS: &[&str] = &["XDG_RUNTIME_DIR", "focus", "spot", "started"];

/// Every key a Python script in `extras/scripts` looks up, as `x["key"]` or
/// `.get("key")`, is a field or a variant of a protocol type, or one of
/// `OTHER_KEYS`.
#[test]
fn scripts_look_up_only_keys_the_protocol_has() {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"[\w)\]]\[\s*(?:"([^"]*)"|'([^']*)')\s*\]|\.get\(\s*(?:"([^"]*)"|'([^']*)')\s*[,)]"#,
        )
        .unwrap()
    });
    let names = protocol_names();
    let mut problems = Vec::new();
    let mut counts = BTreeMap::new();
    let mut others_used = BTreeSet::new();
    for path in scripts() {
        let text = read(&path);
        let python = text
            .lines()
            .next()
            .is_some_and(|first| first.starts_with("#!") && first.contains("python"))
            || path.extension().is_some_and(|ext| ext == "py");
        if !python {
            continue;
        }
        let script = path.strip_prefix(repo()).unwrap().display().to_string();
        for caps in KEY.captures_iter(&text) {
            *counts.entry("keys looked up in scripts").or_default() += 1;
            let key = (1..=4).find_map(|i| caps.get(i)).unwrap().as_str();
            let line = 1 + text[..caps.get(0).unwrap().start()].matches('\n').count();
            if let Some(other) = OTHER_KEYS.iter().find(|other| **other == key) {
                others_used.insert(*other);
            } else if !names.contains(key) {
                problems.push(format!(
                    "  {script}:{line}: looks up `{key}`, which no protocol type has: fix the \
                     script, or add it to OTHER_KEYS in src/tests/ipc_docs.rs if it is a key of \
                     something else"
                ));
            }
        }
    }
    for key in OTHER_KEYS {
        if !others_used.contains(key) {
            problems.push(format!(
                "  OTHER_KEYS in src/tests/ipc_docs.rs has `{key}`, which no script looks up: \
                 drop it"
            ));
        }
    }
    report(&problems, "the keys the scripts look up");
    at_least(&counts, &[("keys looked up in scripts", 20)]);
}

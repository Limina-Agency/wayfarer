//! The JSON wire format's version and the warnings a request draws, shared
//! by every surface that takes request JSON: the C library, the command line
//! and any host that parses requests itself.
//!
//! A request may carry `"apiVersion"` at its top level. Absent, it is taken
//! to be [`API_VERSION`]; any other value fails with
//! `unsupported_api_version` ([`WireError::UnsupportedApiVersion`]), which
//! names the version this build speaks. One build speaks one version.
//!
//! A request that parses may still draw warnings ([`Warning`]): a key no
//! request type knows (`unknown_key`), the snake_case spelling of a
//! camelCase key (`alias`), or a key or value that is deprecated
//! (`deprecated`). Each names where in the request it was found. The
//! request is answered as if the key were absent (unknown) or spelled the
//! camelCase way (alias); a later release rejects them, so a host that logs
//! the warnings learns of the change before it happens.
//!
//! Every result object then carries `"apiVersion"` and `"warnings"` ahead of
//! its own keys ([`stamped`]).
//!
//! ```
//! use serde::Deserialize;
//! use wayfarer_package::wire::{self, WarningCode};
//!
//! #[derive(Debug, Deserialize)]
//! #[serde(rename_all = "camelCase")]
//! struct Request {
//!     max_distance_m: u32,
//!     #[serde(default, alias = "dry_run")]
//!     dry_run: bool,
//! }
//!
//! let parsed = wire::from_str::<Request>(
//!     r#"{"apiVersion": 1, "maxDistanceM": 10, "dry_run": true, "colour": "red"}"#,
//! )
//! .unwrap();
//! assert!(parsed.request.dry_run);
//! let codes: Vec<_> = parsed.warnings.iter().map(|w| (w.code, w.path.as_str())).collect();
//! assert_eq!(codes, [(WarningCode::UnknownKey, "colour"), (WarningCode::Alias, "dry_run")]);
//!
//! let json = serde_json::to_string(&wire::stamped(&serde_json::json!({"ok": true}), &parsed.warnings)).unwrap();
//! assert!(json.starts_with(r#"{"apiVersion":1,"warnings":[{"code":"unknown_key""#));
//!
//! assert_eq!(
//!     wire::from_str::<Request>(r#"{"apiVersion": 2, "maxDistanceM": 1}"#).unwrap_err().code(),
//!     "unsupported_api_version",
//! );
//! ```
//!
//! # What is checked
//!
//! Keys are checked in every object a request type reads as a struct, at
//! any depth. Objects read as maps (edge id to multiplier, say) hold data,
//! not keys, and are not checked; nor is what a type reads through
//! `#[serde(flatten)]` or an untagged enum, which serde buffers before the
//! type sees it. A request type built that way checks its parts itself with a
//! [`Reader`].

use std::cell::RefCell;
use std::fmt;

use serde::de::value::BorrowedStrDeserializer;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// The version of the JSON wire format this build speaks. It changes only in
/// a release that changes the wire incompatibly, and stays `1` through 1.x.
pub const API_VERSION: u32 = 1;

/// The most warnings one request reports; the rest are dropped.
pub const MAX_WARNINGS: usize = 100;

/// The key of the wire version in requests and results.
pub const API_VERSION_KEY: &str = "apiVersion";

/// What a [`Warning`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    /// A key the request type does not know. It is ignored; a later release
    /// rejects it.
    UnknownKey,
    /// The snake_case spelling of a camelCase key. It is read as the
    /// camelCase key; a later release rejects it.
    Alias,
    /// A key or value that still works but is deprecated: the message names
    /// what replaces it.
    Deprecated,
}

impl WarningCode {
    /// The code as it appears on the wire (`unknown_key`, `alias`,
    /// `deprecated`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownKey => "unknown_key",
            Self::Alias => "alias",
            Self::Deprecated => "deprecated",
        }
    }
}

impl fmt::Display for WarningCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Something in a request that was accepted but should change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    pub code: WarningCode,
    /// Where in the request: keys joined by `.`, array indexes in brackets
    /// (`locations[1].options.heading_deg`); empty for the request itself.
    pub path: String,
    /// What to do about it, in English.
    pub message: String,
}

impl Warning {
    pub fn new(code: WarningCode, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
            message: message.into(),
        }
    }
}

/// A request read from the wire, with the warnings it drew.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed<T> {
    pub request: T,
    pub warnings: Vec<Warning>,
}

/// Why request JSON could not be read.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    /// The text is not JSON, or not JSON of the request's shape.
    #[error("{0}")]
    Invalid(String),
    /// The request asks for a wire version this build does not speak.
    #[error(
        "apiVersion {requested} is not supported: this build speaks apiVersion {}",
        API_VERSION
    )]
    UnsupportedApiVersion {
        /// The request's `apiVersion`, as it was sent.
        requested: Value,
    },
}

impl WireError {
    /// The error's code on the wire: `invalid_argument` or
    /// `unsupported_api_version`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid_argument",
            Self::UnsupportedApiVersion { .. } => "unsupported_api_version",
        }
    }
}

/// Reads a request from JSON text: checks and removes its `apiVersion`, then
/// deserializes the rest, collecting warnings.
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<Parsed<T>, WireError> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| WireError::Invalid(error.to_string()))?;
    from_value(value)
}

/// [`from_str`] on JSON already parsed.
pub fn from_value<T: DeserializeOwned>(mut value: Value) -> Result<Parsed<T>, WireError> {
    take_api_version(&mut value)?;
    let reader = Reader::new();
    let request = reader.read(&value, "")?;
    Ok(Parsed {
        request,
        warnings: reader.into_warnings(),
    })
}

/// Removes `apiVersion` from the top level of a request object, failing
/// unless it is absent or [`API_VERSION`].
pub fn take_api_version(value: &mut Value) -> Result<(), WireError> {
    let Value::Object(object) = value else {
        return Ok(());
    };
    match object.remove(API_VERSION_KEY) {
        None => Ok(()),
        Some(Value::Number(number)) if number.as_u64() == Some(u64::from(API_VERSION)) => Ok(()),
        Some(requested) => Err(WireError::UnsupportedApiVersion { requested }),
    }
}

/// Deserializes the parts of one request and collects their warnings, for
/// request types that cannot be read in one pass (see the module docs).
#[derive(Debug, Default)]
pub struct Reader {
    state: State,
}

impl Reader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deserializes `value`, found at `path` in the request (`""` for the
    /// request itself), adding its warnings to this reader's.
    pub fn read<T: DeserializeOwned>(&self, value: &Value, path: &str) -> Result<T, WireError> {
        self.state.error_path.replace(None);
        let root = Segment::Root(path);
        T::deserialize(Tracked {
            value,
            path: &root,
            state: &self.state,
        })
        .map_err(|error| {
            let at = self.state.error_path.take().unwrap_or_default();
            if at.is_empty() {
                WireError::Invalid(error.to_string())
            } else {
                WireError::Invalid(format!("{error} at `{at}`"))
            }
        })
    }

    /// Adds a warning of the caller's own.
    pub fn warn(&self, warning: Warning) {
        self.state.push(warning);
    }

    /// The warnings so far, in the order they were found.
    pub fn into_warnings(self) -> Vec<Warning> {
        self.state.warnings.into_inner()
    }
}

/// A result with `apiVersion` and `warnings` ahead of its own keys, as every
/// result object on the wire carries them. `result` must serialize as an
/// object (a struct or a map).
pub fn stamped<'a, T: Serialize + ?Sized>(
    result: &'a T,
    warnings: &'a [Warning],
) -> Stamped<'a, T> {
    Stamped {
        api_version: API_VERSION,
        warnings,
        result,
    }
}

/// See [`stamped`].
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stamped<'a, T: Serialize + ?Sized> {
    api_version: u32,
    warnings: &'a [Warning],
    #[serde(flatten)]
    result: &'a T,
}

/// Inserts `apiVersion` and `warnings` into a result object built as a
/// [`Value`] (other values are left alone).
pub fn stamp_value(value: &mut Value, warnings: &[Warning]) {
    if let Value::Object(object) = value {
        object.insert(API_VERSION_KEY.into(), Value::from(API_VERSION));
        object.insert(
            "warnings".into(),
            serde_json::to_value(warnings).expect("warnings serialize"),
        );
    }
}

/// Deprecated values of enums, by the serde name of the enum: the wire name
/// of the value and what replaces it.
const DEPRECATED_VALUES: &[(&str, &str, &str)] = &[(
    "MobilityProfile",
    "default",
    "the profile `default` is deprecated: use `wheeled`, which routes the same",
)];

#[derive(Debug, Default)]
struct State {
    warnings: RefCell<Vec<Warning>>,
    /// The innermost path at which deserializing failed.
    error_path: RefCell<Option<String>>,
}

impl State {
    fn push(&self, warning: Warning) {
        let mut warnings = self.warnings.borrow_mut();
        if warnings.len() < MAX_WARNINGS {
            warnings.push(warning);
        }
    }

    fn failed_at(&self, path: &Segment<'_>) {
        let mut error_path = self.error_path.borrow_mut();
        if error_path.is_none() {
            *error_path = Some(path.render());
        }
    }
}

/// A path in the request, kept as a chain on the stack and rendered only
/// when a warning or an error needs it.
enum Segment<'a> {
    Root(&'a str),
    Key(&'a str, &'a Segment<'a>),
    Index(usize, &'a Segment<'a>),
}

impl Segment<'_> {
    fn render(&self) -> String {
        let mut text = String::new();
        self.render_into(&mut text);
        text
    }

    fn render_into(&self, text: &mut String) {
        match self {
            Self::Root(root) => text.push_str(root),
            Self::Key(key, parent) => {
                parent.render_into(text);
                if !text.is_empty() {
                    text.push('.');
                }
                text.push_str(key);
            }
            Self::Index(index, parent) => {
                parent.render_into(text);
                text.push_str(&format!("[{index}]"));
            }
        }
    }
}

/// `blocked_edge_ids` → `blockedEdgeIds`.
fn camel_case(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper = false;
    for character in key.chars() {
        if character == '_' {
            upper = true;
        } else if upper {
            out.extend(character.to_uppercase());
            upper = false;
        } else {
            out.push(character);
        }
    }
    out
}

/// The warning, if any, for `key` in a struct reading `fields` (serde lists
/// a field's aliases with its name).
fn check_key(key: &str, fields: &[&str], path: &Segment<'_>) -> Option<Warning> {
    if key.contains('_') {
        let camel = camel_case(key);
        if camel != key && fields.contains(&camel.as_str()) {
            let path = Segment::Key(key, path).render();
            return Some(Warning::new(
                WarningCode::Alias,
                path,
                format!("`{key}` is a deprecated spelling of `{camel}`: send `{camel}`"),
            ));
        }
    }
    if fields.contains(&key) {
        return None;
    }
    Some(Warning::new(
        WarningCode::UnknownKey,
        Segment::Key(key, path).render(),
        format!("unknown key `{key}` is ignored; a later release rejects it"),
    ))
}

/// A deserializer over a request's JSON that records warnings as it goes.
struct Tracked<'de, 'p> {
    value: &'de Value,
    path: &'p Segment<'p>,
    state: &'p State,
}

impl<'de, 'p> Tracked<'de, 'p> {
    fn fail(&self, error: serde_json::Error) -> serde_json::Error {
        self.state.failed_at(self.path);
        error
    }
}

type Error = serde_json::Error;

macro_rules! forward_to_value {
    ($($method:ident)*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
                let value = self.value;
                value.$method(visitor).map_err(|error| self.fail(error))
            }
        )*
    };
}

impl<'de, 'p> Deserializer<'de> for Tracked<'de, 'p> {
    type Error = Error;

    forward_to_value! {
        deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32 deserialize_i64
        deserialize_i128 deserialize_u8 deserialize_u16 deserialize_u32 deserialize_u64
        deserialize_u128 deserialize_f32 deserialize_f64 deserialize_char deserialize_str
        deserialize_string deserialize_bytes deserialize_byte_buf deserialize_unit
        deserialize_identifier
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            Value::Array(items) => self.visit_array(items, visitor),
            Value::Object(object) => self.visit_object(object, None, visitor),
            value => value
                .deserialize_any(visitor)
                .map_err(|error| self.fail(error)),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            Value::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let value = self.value;
        value
            .deserialize_unit_struct(name, visitor)
            .map_err(|error| self.fail(error))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            Value::Array(items) => self.visit_array(items, visitor),
            value => value
                .deserialize_seq(visitor)
                .map_err(|error| self.fail(error)),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.value {
            Value::Object(object) => self.visit_object(object, None, visitor),
            value => value
                .deserialize_map(visitor)
                .map_err(|error| self.fail(error)),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.value {
            Value::Object(object) => self.visit_object(object, Some(fields), visitor),
            Value::Array(items) => self.visit_array(items, visitor),
            value => value
                .deserialize_struct(name, fields, visitor)
                .map_err(|error| self.fail(error)),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let (variant, value) = match self.value {
            Value::String(variant) => (variant.as_str(), None),
            Value::Object(object) if object.len() == 1 => {
                let (variant, value) = object.iter().next().expect("one entry");
                (variant.as_str(), Some(value))
            }
            value => {
                return value
                    .deserialize_enum(name, variants, visitor)
                    .map_err(|error| self.fail(error));
            }
        };
        if let Some((_, _, message)) = DEPRECATED_VALUES
            .iter()
            .find(|(enum_name, deprecated, _)| *enum_name == name && *deprecated == variant)
        {
            self.state.push(Warning::new(
                WarningCode::Deprecated,
                self.path.render(),
                *message,
            ));
        }
        let path = self.path;
        let state = self.state;
        visitor
            .visit_enum(Enum {
                variant,
                value,
                path,
                state,
            })
            .inspect_err(|_| state.failed_at(path))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }
}

impl<'de, 'p> Tracked<'de, 'p> {
    fn visit_array<V: Visitor<'de>>(
        self,
        items: &'de [Value],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let path = self.path;
        let state = self.state;
        let mut seq = Seq {
            items: items.iter(),
            index: 0,
            path,
            state,
        };
        let value = visitor
            .visit_seq(&mut seq)
            .inspect_err(|_| state.failed_at(path))?;
        if seq.items.len() == 0 {
            Ok(value)
        } else {
            state.failed_at(path);
            Err(de::Error::invalid_length(
                items.len(),
                &"fewer elements in array",
            ))
        }
    }

    fn visit_object<V: Visitor<'de>>(
        self,
        object: &'de Map<String, Value>,
        fields: Option<&'static [&'static str]>,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let path = self.path;
        let state = self.state;
        if let Some(fields) = fields {
            for key in object.keys() {
                if let Some(warning) = check_key(key, fields, path) {
                    state.push(warning);
                }
            }
        }
        visitor
            .visit_map(Object {
                entries: object.iter(),
                pending: None,
                path,
                state,
            })
            .inspect_err(|_| state.failed_at(path))
    }
}

struct Seq<'de, 'p> {
    items: std::slice::Iter<'de, Value>,
    index: usize,
    path: &'p Segment<'p>,
    state: &'p State,
}

impl<'de, 'p> SeqAccess<'de> for Seq<'de, 'p> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        let Some(value) = self.items.next() else {
            return Ok(None);
        };
        let path = Segment::Index(self.index, self.path);
        self.index += 1;
        seed.deserialize(Tracked {
            value,
            path: &path,
            state: self.state,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

struct Object<'de, 'p> {
    entries: serde_json::map::Iter<'de>,
    pending: Option<(&'de str, &'de Value)>,
    path: &'p Segment<'p>,
    state: &'p State,
}

impl<'de, 'p> MapAccess<'de> for Object<'de, 'p> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.pending = Some((key.as_str(), value));
        seed.deserialize(Key(key)).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let (key, value) = self
            .pending
            .take()
            .ok_or_else(|| <Error as de::Error>::custom("value is missing"))?;
        let path = Segment::Key(key, self.path);
        seed.deserialize(Tracked {
            value,
            path: &path,
            state: self.state,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

/// An object key, which may also be read as a number (`{"17": 1.5}` for a
/// map keyed by edge id) or a bool, as `serde_json` reads keys.
struct Key<'de>(&'de str);

macro_rules! parse_key {
    ($($method:ident => $visit:ident),*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
                match self.0.parse() {
                    Ok(number) => visitor.$visit(number),
                    Err(_) => Err(de::Error::invalid_value(de::Unexpected::Str(self.0), &visitor)),
                }
            }
        )*
    };
}

impl<'de> Deserializer<'de> for Key<'de> {
    type Error = Error;

    parse_key! {
        deserialize_i8 => visit_i8, deserialize_i16 => visit_i16, deserialize_i32 => visit_i32,
        deserialize_i64 => visit_i64, deserialize_i128 => visit_i128,
        deserialize_u8 => visit_u8, deserialize_u16 => visit_u16, deserialize_u32 => visit_u32,
        deserialize_u64 => visit_u64, deserialize_u128 => visit_u128,
        deserialize_f32 => visit_f32, deserialize_f64 => visit_f64, deserialize_bool => visit_bool
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_str(self.0)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        BorrowedStrDeserializer::<Error>::new(self.0).deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        char str string bytes byte_buf unit unit_struct seq tuple tuple_struct map struct
        identifier ignored_any
    }
}

struct Enum<'de, 'p> {
    variant: &'de str,
    value: Option<&'de Value>,
    path: &'p Segment<'p>,
    state: &'p State,
}

impl<'de, 'p> EnumAccess<'de> for Enum<'de, 'p> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self), Error> {
        let variant = seed.deserialize(self.variant.into_deserializer())?;
        Ok((variant, self))
    }
}

impl<'de, 'p> VariantAccess<'de> for Enum<'de, 'p> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        match self.value {
            None | Some(Value::Null) => Ok(()),
            Some(value) => Err(de::Error::invalid_type(unexpected(value), &"unit variant")),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        let Some(value) = self.value else {
            return Err(de::Error::invalid_type(
                de::Unexpected::UnitVariant,
                &"newtype variant",
            ));
        };
        let path = Segment::Key(self.variant, self.path);
        seed.deserialize(Tracked {
            value,
            path: &path,
            state: self.state,
        })
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, Error> {
        let Some(value) = self.value else {
            return Err(de::Error::invalid_type(
                de::Unexpected::UnitVariant,
                &"tuple variant",
            ));
        };
        let path = Segment::Key(self.variant, self.path);
        Tracked {
            value,
            path: &path,
            state: self.state,
        }
        .deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let Some(value) = self.value else {
            return Err(de::Error::invalid_type(
                de::Unexpected::UnitVariant,
                &"struct variant",
            ));
        };
        let path = Segment::Key(self.variant, self.path);
        Tracked {
            value,
            path: &path,
            state: self.state,
        }
        .deserialize_struct("", fields, visitor)
    }
}

fn unexpected(value: &Value) -> de::Unexpected<'_> {
    match value {
        Value::Null => de::Unexpected::Unit,
        Value::Bool(value) => de::Unexpected::Bool(*value),
        Value::Number(_) => de::Unexpected::Other("number"),
        Value::String(value) => de::Unexpected::Str(value),
        Value::Array(_) => de::Unexpected::Seq,
        Value::Object(_) => de::Unexpected::Map,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct Inner {
        #[serde(default, alias = "heading_deg")]
        heading_deg: Option<u16>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "snake_case")]
    enum Profile {
        Default,
        Wheeled,
        Shaped { size_m: u32 },
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase")]
    struct Outer {
        locations: Vec<Inner>,
        #[serde(default)]
        multipliers: BTreeMap<u64, f64>,
        #[serde(default)]
        profile: Option<Profile>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Strict {
        point: [f64; 2],
    }

    fn codes(warnings: &[Warning]) -> Vec<(WarningCode, &str)> {
        warnings
            .iter()
            .map(|warning| (warning.code, warning.path.as_str()))
            .collect()
    }

    #[test]
    fn nested_aliases_and_unknown_keys_are_reported_with_their_paths() {
        let parsed = from_str::<Outer>(
            r#"{"locations": [{"headingDeg": 1}, {"heading_deg": 2, "x": 0}],
                "multipliers": {"17": 1.5}, "extra": {"a": 1}}"#,
        )
        .unwrap();
        assert_eq!(parsed.request.locations[1].heading_deg, Some(2));
        assert_eq!(parsed.request.multipliers[&17], 1.5);
        assert_eq!(
            codes(&parsed.warnings),
            [
                (WarningCode::UnknownKey, "extra"),
                (WarningCode::Alias, "locations[1].heading_deg"),
                (WarningCode::UnknownKey, "locations[1].x"),
            ]
        );
    }

    #[test]
    fn deprecated_values_warn_and_still_parse() {
        #[derive(Debug, Deserialize)]
        struct Request {
            profile: MobilityProfileLike,
        }
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(rename = "MobilityProfile", rename_all = "snake_case")]
        enum MobilityProfileLike {
            Default,
            Wheeled,
        }
        let parsed = from_str::<Request>(r#"{"profile": "default"}"#).unwrap();
        assert_eq!(parsed.request.profile, MobilityProfileLike::Default);
        assert_eq!(
            codes(&parsed.warnings),
            [(WarningCode::Deprecated, "profile")]
        );
        assert!(
            from_str::<Request>(r#"{"profile": "wheeled"}"#)
                .unwrap()
                .warnings
                .is_empty()
        );
    }

    #[test]
    fn struct_variants_are_checked() {
        let parsed =
            from_str::<Outer>(r#"{"locations": [], "profile": {"shaped": {"size_m": 3, "q": 1}}}"#)
                .unwrap();
        assert_eq!(parsed.request.profile, Some(Profile::Shaped { size_m: 3 }));
        assert_eq!(
            codes(&parsed.warnings),
            [(WarningCode::UnknownKey, "profile.shaped.q")]
        );
        let parsed = from_str::<Outer>(r#"{"locations": [], "profile": "wheeled"}"#).unwrap();
        assert_eq!(parsed.request.profile, Some(Profile::Wheeled));
        let _ = Profile::Default;
    }

    #[test]
    fn api_version_is_checked_and_removed() {
        // `deny_unknown_fields` would refuse the key if it stayed.
        let parsed = from_str::<Strict>(r#"{"apiVersion": 1, "point": [1, 2]}"#).unwrap();
        assert_eq!(parsed.request.point, [1.0, 2.0]);
        for version in ["2", "0", "\"1\"", "1.5", "null"] {
            let error =
                from_str::<Strict>(&format!(r#"{{"apiVersion": {version}, "point": [1, 2]}}"#))
                    .unwrap_err();
            assert_eq!(error.code(), "unsupported_api_version", "{version}");
            assert!(error.to_string().contains("speaks apiVersion 1"));
        }
    }

    #[test]
    fn errors_name_where_they_happened() {
        let error = from_str::<Outer>(r#"{"locations": [{}, {"headingDeg": "north"}]}"#)
            .unwrap_err()
            .to_string();
        assert!(error.ends_with("at `locations[1].headingDeg`"), "{error}");
        let error = from_str::<Strict>(r#"{"point": [1, 2], "pont": 1}"#)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown field `pont`"), "{error}");
        let error = from_str::<Strict>("{").unwrap_err();
        assert_eq!(error.code(), "invalid_argument");
        assert!(error.to_string().contains("line 1"));
    }

    #[test]
    fn warnings_are_capped() {
        let items = (0..2 * MAX_WARNINGS)
            .map(|_| r#"{"x": 1}"#)
            .collect::<Vec<_>>()
            .join(",");
        let parsed = from_str::<Outer>(&format!(r#"{{"locations": [{items}]}}"#)).unwrap();
        assert_eq!(parsed.warnings.len(), MAX_WARNINGS);
    }

    #[test]
    fn results_are_stamped_in_front() {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Result {
            distance_m: f64,
        }
        let warnings = [Warning::new(WarningCode::UnknownKey, "x", "m")];
        assert_eq!(
            serde_json::to_string(&stamped(&Result { distance_m: 1.5 }, &warnings)).unwrap(),
            r#"{"apiVersion":1,"warnings":[{"code":"unknown_key","path":"x","message":"m"}],"distanceM":1.5}"#
        );
        let mut value = serde_json::json!({"a": 1});
        stamp_value(&mut value, &[]);
        assert_eq!(
            value,
            serde_json::json!({"a": 1, "apiVersion": 1, "warnings": []})
        );
    }

    #[test]
    fn values_parse_as_serde_json_parses_them() {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(rename_all = "camelCase")]
        struct Mixed {
            a: u8,
            b: i64,
            c: f32,
            d: Option<String>,
            e: (u32, bool),
            f: Vec<Option<u64>>,
            g: char,
            #[serde(default)]
            h: (),
        }
        let text =
            r#"{"a": 255, "b": -3, "c": 1.5, "d": null, "e": [4, true], "f": [1, null], "g": "x"}"#;
        assert_eq!(
            from_str::<Mixed>(text).unwrap().request,
            serde_json::from_str::<Mixed>(text).unwrap()
        );
        assert!(from_str::<Mixed>(&text.replace("255", "256")).is_err());
    }
}

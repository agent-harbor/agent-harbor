// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plain RFC 8259 JSON values: the one way this crate turns provider (or
//! plugin) JSON text into a [`serde_json::Value`].
//!
//! `serde_json::Value`'s own `Deserialize` is not plain JSON in this build.
//! This crate enables serde_json's `raw_value` feature (for the exact byte
//! spans of [`crate::json_span`]), and Cargo feature unification can enable
//! it for every crate in a build anyway. With it, `Value` treats an object
//! whose first key is `$serde_json::private::RawValue` as a serialized
//! `RawValue`: it parses that member's string as a second JSON document and
//! returns that document in place of the object (serde_json
//! `value/de.rs`, `KeyClass::RawValue`; the key is compared after
//! unescaping, so `"$serde_json::private::Raw\u0056alue"` is the same key).
//! For a proxy that must understand provider bytes exactly as they are
//! written that is wrong twice: a payload can make itself mean another
//! payload, and the second document is parsed without ever passing the JSON
//! shape meter ([`crate::limits::JsonShapeMeter`]), so it escapes the depth
//! and token limits.
//!
//! [`from_str`] builds the same [`Value`] through a visitor that reads every
//! key as an ordinary key. Everything else is exactly `Value`'s behavior,
//! because everything else is serde_json's deserializer: the same syntax,
//! UTF-8, escape, number-range and 128-level recursion checks, the same
//! error messages, the same numbers (`u64`, `i64`, else `f64`), and the
//! same duplicate-key rule (`Map::insert`: the last value wins). The
//! response decoders, tool-argument documents, proposal validation and the
//! two `Value` fields of the public item types all go through it; the
//! WebSocket terminal predicate (`openai_responses::terminal_event_type`)
//! walks the same deserializer with a visitor of its own that likewise
//! reads every key as an ordinary key.

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

/// Parse `text` as one plain JSON document.
pub(crate) fn from_str(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str::<Plain>(text).map(|plain| plain.0)
}

/// `#[serde(deserialize_with)]` for a [`Value`] field.
pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    Plain::deserialize(deserializer).map(|plain| plain.0)
}

/// `#[serde(deserialize_with)]` for an `Option<Value>` field (`null` is
/// `None`, as for a derived `Option<Value>`).
pub(crate) fn deserialize_option<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Value>, D::Error> {
    Option::<Plain>::deserialize(deserializer).map(|plain| plain.map(|plain| plain.0))
}

/// A [`Value`] deserialized with every object key read as an ordinary key.
struct Plain(Value);

impl<'de> Deserialize<'de> for Plain {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PlainVisitor).map(Plain)
    }
}

/// Builds a [`Value`] from exactly the calls serde_json's deserializer makes
/// for one JSON value in `deserialize_any`: booleans, `u64` / `i64` / `f64`
/// numbers, strings (borrowed or unescaped into scratch, both through
/// `visit_str`), `null` as unit, arrays and objects. It is meant for JSON
/// input only.
struct PlainVisitor;

impl<'de> Visitor<'de> for PlainVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(Plain(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut values = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let Plain(value) = map.next_value()?;
            values.insert(key, value);
        }
        Ok(Value::Object(values))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

    fn object(members: &[(&str, Value)]) -> Value {
        let mut map = Map::new();
        for (key, value) in members {
            map.insert((*key).to_owned(), value.clone());
        }
        Value::Object(map)
    }

    /// The hazard [`from_str`] exists for is present in this build:
    /// `serde_json::Value` replaces an object whose first key is the
    /// raw-value key by the document in its string (also when the key is
    /// escaped), rejects other members beside it, and parses the inner
    /// document with a recursion budget of its own.
    #[test]
    fn serde_json_value_reinterprets_the_raw_value_key() {
        crate::test_log::run_logged("serde_json_value_reinterprets_the_raw_value_key", |_log| {
            let value = |text: &str| serde_json::from_str::<Value>(text);
            assert_eq!(
                value(r#"{"$serde_json::private::RawValue":"[1,{\"type\":\"error\"}]"}"#).ok(),
                Some(Value::Array(vec![
                    Value::from(1),
                    object(&[("type", Value::from("error"))])
                ]))
            );
            assert_eq!(
                value(r#"{"$serde_json::private::Raw\u0056alue":"7"}"#).ok(),
                Some(Value::from(7))
            );
            assert!(value(r#"{"$serde_json::private::RawValue":"1","type":"error"}"#).is_err());
            // 127 levels inside a string inside 3: 130 levels, past
            // serde_json's 128, parse as a `Value` but not as plain JSON.
            let deep = format!("{}0{}", "[".repeat(127), "]".repeat(127));
            let wrapper = object(&[(RAW_VALUE_KEY, Value::from(deep.clone()))]);
            let wrapper = serde_json::to_string(&wrapper).expect("serializable");
            assert!(value(&format!("[[{wrapper}]]")).is_ok());
            assert!(from_str(&format!("[[[{deep}]]]")).is_err());
            assert!(value(&format!("[[[{deep}]]]")).is_err());
        });
    }

    /// Every key is an ordinary key: the raw-value key first, escaped,
    /// nested, beside other members or wrapping a non-string, and the
    /// `arbitrary_precision` number key too (that feature must stay off: it
    /// would turn every number into such an object, which this test
    /// detects through the plain `7`).
    #[test]
    fn plain_json_reads_every_key_as_an_ordinary_key() {
        crate::test_log::run_logged("plain_json_reads_every_key_as_an_ordinary_key", |_log| {
            let wrapped = r#"{"type":"response.completed"}"#;
            let cases: Vec<(&str, Value)> = vec![
                (
                    r#"{"$serde_json::private::RawValue":"{\"type\":\"response.completed\"}"}"#,
                    object(&[(RAW_VALUE_KEY, Value::from(wrapped))]),
                ),
                (
                    r#"{"$serde_json::private::RawValue":"1","type":"error"}"#,
                    object(&[
                        (RAW_VALUE_KEY, Value::from("1")),
                        ("type", Value::from("error")),
                    ]),
                ),
                (
                    r#"{"$serde_json::private::Raw\u0056alue":"7"}"#,
                    object(&[(RAW_VALUE_KEY, Value::from("7"))]),
                ),
                (
                    r#"{"type":"x","r":[{"$serde_json::private::RawValue":"{"}]}"#,
                    object(&[
                        ("type", Value::from("x")),
                        (
                            "r",
                            Value::Array(vec![object(&[(RAW_VALUE_KEY, Value::from("{"))])]),
                        ),
                    ]),
                ),
                (
                    r#"{"a":1,"$serde_json::private::RawValue":"[2]"}"#,
                    object(&[("a", Value::from(1)), (RAW_VALUE_KEY, Value::from("[2]"))]),
                ),
                (
                    r#"{"$serde_json::private::RawValue":{"type":"x"}}"#,
                    object(&[(RAW_VALUE_KEY, object(&[("type", Value::from("x"))]))]),
                ),
                (
                    r#"{"$serde_json::private::Number":"1"}"#,
                    object(&[("$serde_json::private::Number", Value::from("1"))]),
                ),
                ("7", Value::from(7)),
            ];
            for (text, expected) in cases {
                assert_eq!(from_str(text).ok(), Some(expected), "{text}");
            }
        });
    }

    /// Without the raw-value key, [`from_str`] is `serde_json::Value`
    /// exactly: equal values, and the same error message for every
    /// rejected document.
    #[test]
    fn plain_json_equals_serde_json_value_without_the_raw_value_key() {
        crate::test_log::run_logged(
            "plain_json_equals_serde_json_value_without_the_raw_value_key",
            |_log| {
                let nested = |depth: usize| format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
                let mut corpus: Vec<String> = [
                    "null",
                    "true",
                    "false",
                    "0",
                    "-0",
                    "7",
                    "-7",
                    "18446744073709551615",
                    "18446744073709551616",
                    "-9223372036854775808",
                    "-9223372036854775809",
                    "1.5",
                    "-1.5e3",
                    "1e308",
                    "1e400",
                    "-1e400",
                    "1e-400",
                    "0.1e1",
                    "01",
                    "\"\"",
                    "\"\\u00e9\\ud83d\\ude00\"",
                    "\"\\ud800\"",
                    "\"\\x\"",
                    "[]",
                    "{}",
                    "[1,[2,{\"a\":[3]}]]",
                    "{\"a\":1,\"a\":2}",
                    "{\"a\":1,\"b\":2,\"a\":3}",
                    "{\"b\":1,\"a\":2}",
                    "{\"t\\u0079pe\":\"x\"}",
                    " \t\r\n{} \n",
                    "\u{c}{}",
                    "{}x",
                    "{}{}",
                    "[1,]",
                    "{\"a\":1,}",
                    "{\"a\"}",
                    "{\"a\":",
                    "",
                    "[",
                    "{\"$serde_json::private::RawValuE\":\"1\"}",
                    "\u{feff}{}",
                    "NaN",
                    "{'a':1}",
                    "{a:1}",
                    "[1 2]",
                ]
                .iter()
                .map(|text| (*text).to_owned())
                .collect();
                for depth in [1, 64, 127, 128, 129, 200] {
                    corpus.push(nested(depth));
                }
                for text in &corpus {
                    let plain = from_str(text).map_err(|error| error.to_string());
                    let value =
                        serde_json::from_str::<Value>(text).map_err(|error| error.to_string());
                    assert_eq!(plain, value, "{text:?}");
                }
            },
        );
    }

    /// The source-level guard: outside this module no `src/` file
    /// deserializes JSON into anything but the typed raw-span and terminal
    /// predicate targets, so every `Value` the crate builds from text is
    /// built by [`from_str`] or [`deserialize`]. It is lexical: it cannot see
    /// an inferred `text.parse()` into a `Value` or a newly derived
    /// `Deserialize` on a `Value` field (the two existing ones are pinned by
    /// round-trip tests).
    #[test]
    fn no_other_source_builds_a_value_from_json_text() {
        crate::test_log::run_logged("no_other_source_builds_a_value_from_json_text", |_log| {
            let allowed = [
                "serde_json::from_str::<&RawValue>(",
                "serde_json::from_str::<HashMap<String, &RawValue>>(",
                "serde_json::from_str::<Vec<&RawValue>>(",
                "serde_json::from_slice::<EventHead>(",
            ];
            let mut sources = Vec::new();
            let mut pending =
                vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
            while let Some(path) = pending.pop() {
                for entry in std::fs::read_dir(&path).expect("read src") {
                    let path = entry.expect("dir entry").path();
                    if path.is_dir() {
                        pending.push(path);
                    } else if path.extension().is_some_and(|ext| ext == "rs")
                        && !path.ends_with("plain_json.rs")
                    {
                        sources.push(path);
                    }
                }
            }
            assert!(sources.len() > 20, "found {} sources", sources.len());
            let mut offending = Vec::new();
            for path in &sources {
                let text = std::fs::read_to_string(path).expect("read source");
                for (number, line) in text.lines().enumerate() {
                    // Besides the `serde_json::from_*` functions: the
                    // `FromStr` spellings of a `Value` parse, a hand-built
                    // serde_json `Deserializer`, and an import that brings
                    // `from_*` into scope unqualified.
                    let calls = [
                        "serde_json::from_",
                        "Value::deserialize",
                        "from_value",
                        "parse::<Value>",
                        "parse::<serde_json::Value>",
                        "Value::from_str",
                        "serde_json::Deserializer",
                    ];
                    let mut hits = 0;
                    for call in calls {
                        for (at, _) in line.match_indices(call) {
                            if !allowed.iter().any(|ok| line[at..].starts_with(ok)) {
                                hits += 1;
                            }
                        }
                    }
                    let import = line.trim_start().starts_with("use serde_json");
                    if import && line.contains("from_") {
                        hits += 1;
                    }
                    if hits > 0 {
                        offending.push(format!("{}:{}: {line}", path.display(), number + 1));
                    }
                }
            }
            assert!(offending.is_empty(), "{offending:#?}");
        });
    }
}

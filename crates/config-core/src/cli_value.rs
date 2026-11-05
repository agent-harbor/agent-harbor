// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed values for `ah config set` (`specs/Configuration.md` §"Typed values on
//! the command line").
//!
//! A command-line value arrives as text. Writing it as a TOML string whatever
//! the key's type made every integer key (all of `[plugin-host]`) and every
//! boolean key impossible to set through the CLI: `memory-max-bytes =
//! "67108864"` is not an integer, so schema validation refused it. The value is
//! therefore interpreted by the **schema type of the key** it is written to:
//!
//! - The key's accepted types are read from the same runtime schema the loader
//!   validates against ([`key_shape`]), following `$ref`, `allOf`/`anyOf`/
//!   `oneOf` and map-valued `additionalProperties`; `null` is not a writable
//!   type and is ignored.
//! - The text is read as a TOML literal (`67108864`, `64_000`, `true`, `1.5`,
//!   `["a", "b"]`). The literal is used when the key accepts its type (an
//!   integer is also accepted where the key takes a number).
//! - Otherwise the text is used verbatim as a string when the key accepts a
//!   string, so a string key keeps any value, quotes included.
//! - Otherwise the write is refused, naming the types the key accepts.
//! - A key the schema does not describe (the root admits keys it does not
//!   list) or describes without a type is written as a string, exactly as
//!   before.
//!
//! The chosen value is then validated against the schema like any layer, so a
//! range, enum or pattern the schema states still refuses the write.
//!
//! # Refusals never quote the value
//!
//! A configuration value is as likely as not a secret (a token pasted into the
//! wrong key, an API key set on purpose), and a refusal is printed to a terminal
//! and captured in logs. So every [`CliValueError`] names the key and what the
//! key accepts — its types, the values of its enum, its range or pattern —
//! described from the **schema** alone ([`describe_accepted`]), never from the
//! instance. `jsonschema`'s own messages quote the instance
//! (`{"storage":"ghp_…"} is not valid under any of the schemas…`), so they are
//! not used.

use serde_json::Value as J;
use std::collections::BTreeSet;

/// A JSON Schema type a configuration key accepts (`null` excluded).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ValueType {
    Boolean,
    Integer,
    Number,
    String,
    Array,
    Object,
}

impl ValueType {
    fn from_schema_name(name: &str) -> Option<Self> {
        match name {
            "boolean" => Some(Self::Boolean),
            "integer" => Some(Self::Integer),
            "number" => Some(Self::Number),
            "string" => Some(Self::String),
            "array" => Some(Self::Array),
            "object" => Some(Self::Object),
            _ => None,
        }
    }

    /// The type of a JSON value (`None` for `null`).
    fn of_value(value: &J) -> Option<Self> {
        match value {
            J::Null => None,
            J::Bool(_) => Some(Self::Boolean),
            J::Number(number) if number.is_i64() || number.is_u64() => Some(Self::Integer),
            J::Number(_) => Some(Self::Number),
            J::String(_) => Some(Self::String),
            J::Array(_) => Some(Self::Array),
            J::Object(_) => Some(Self::Object),
        }
    }

    /// How an error names the type.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Boolean => "a boolean (true or false)",
            Self::Integer => "an integer",
            Self::Number => "a number",
            Self::String => "a string",
            Self::Array => "an array (TOML inline syntax, e.g. [\"a\", \"b\"])",
            Self::Object => "a table (set its keys one at a time)",
        }
    }
}

/// What the schema says about the value at a dotted key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyShape {
    /// The schema does not describe the key.
    Undescribed,
    /// The schema describes the key but names no type for it.
    Untyped,
    /// The types the schema accepts there.
    Typed(BTreeSet<ValueType>),
}

/// Why a command-line value was not accepted for a key.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum CliValueError {
    /// The text is none of the types the key accepts. The message names the
    /// key and the types, never the value.
    #[error("'{key}' takes {}; the value given is not one", describe_types(.expected))]
    WrongType {
        key: String,
        expected: Vec<ValueType>,
    },
    /// The interpreted value failed schema validation (a range, an enum, a
    /// pattern). The message names the key and what the schema accepts there,
    /// never the value.
    #[error("'{key}' takes {accepts}; the value given is not one")]
    Schema { key: String, accepts: String },
}

impl CliValueError {
    /// The key the value was refused for.
    pub fn key(&self) -> &str {
        match self {
            Self::WrongType { key, .. } | Self::Schema { key, .. } => key,
        }
    }

    /// What the key accepts, described from the schema (never the value).
    pub fn accepts(&self) -> String {
        match self {
            Self::WrongType { expected, .. } => describe_types(expected),
            Self::Schema { accepts, .. } => accepts.clone(),
        }
    }
}

fn describe_types(types: &[ValueType]) -> String {
    let names: Vec<&str> = types.iter().map(|ty| ty.describe()).collect();
    names.join(" or ")
}

/// The shape the runtime configuration schema gives the dotted `key`.
pub fn key_shape(key: &str) -> KeyShape {
    key_shape_in(crate::loader::schema_json(), key)
}

/// [`key_shape`] over an explicit schema document.
pub fn key_shape_in(schema: &J, key: &str) -> KeyShape {
    let parts: Vec<&str> = key.split('.').collect();
    let mut leaves = Vec::new();
    collect_leaves(schema, schema, &parts, &mut Vec::new(), &mut leaves);
    if leaves.is_empty() {
        return KeyShape::Undescribed;
    }
    let mut types = BTreeSet::new();
    for leaf in leaves {
        leaf_types(leaf, &mut types);
    }
    if types.is_empty() {
        KeyShape::Untyped
    } else {
        KeyShape::Typed(types)
    }
}

/// Push onto `out` every subschema that describes the value at `parts` below
/// `node`.
///
/// `following` holds the `$ref`s being followed on the current path, each with
/// the number of key segments still to resolve when it was entered. Only a
/// `$ref` can make the walk revisit a node (the schema document itself is a
/// finite tree), and a `$ref` re-entered with the same number of segments left
/// is a cycle that resolves nothing new, so it is cut there; the same `$ref`
/// entered again further down the key (a recursive type) is followed.
fn collect_leaves<'a>(
    root: &'a J,
    node: &'a J,
    parts: &[&str],
    following: &mut Vec<(&'a str, usize)>,
    out: &mut Vec<&'a J>,
) {
    if let Some(reference) = node.get("$ref").and_then(J::as_str) {
        let entry = (reference, parts.len());
        if following.contains(&entry) {
            return;
        }
        if let Some(target) = reference.strip_prefix('#').and_then(|pointer| root.pointer(pointer))
        {
            following.push(entry);
            collect_leaves(root, target, parts, following, out);
            following.pop();
        }
        return;
    }
    for keyword in ["allOf", "anyOf", "oneOf"] {
        for branch in node.get(keyword).and_then(J::as_array).into_iter().flatten() {
            collect_leaves(root, branch, parts, following, out);
        }
    }
    let Some((head, rest)) = parts.split_first() else {
        out.push(node);
        return;
    };
    if let Some(child) = node.get("properties").and_then(|properties| properties.get(*head)) {
        collect_leaves(root, child, rest, following, out);
    } else if let Some(extra) = node
        .get("additionalProperties")
        .filter(|extra| !matches!(extra, J::Bool(false)))
    {
        collect_leaves(root, extra, rest, following, out);
    }
}

/// Add the types one leaf subschema names (`type`, `enum`, `const`).
fn leaf_types(leaf: &J, types: &mut BTreeSet<ValueType>) {
    match leaf.get("type") {
        Some(J::String(name)) => types.extend(ValueType::from_schema_name(name)),
        Some(J::Array(names)) => {
            types.extend(names.iter().filter_map(J::as_str).filter_map(ValueType::from_schema_name))
        }
        _ => {}
    }
    for value in leaf.get("enum").and_then(J::as_array).into_iter().flatten() {
        types.extend(ValueType::of_value(value));
    }
    if let Some(value) = leaf.get("const") {
        types.extend(ValueType::of_value(value));
    }
}

/// What the runtime configuration schema accepts at the dotted `key`, for a
/// refusal: the values of its enum, or its types with their bounds. Read from
/// the schema alone, so it can never quote a value.
pub fn describe_accepted(key: &str) -> String {
    describe_accepted_in(crate::loader::schema_json(), key)
}

/// [`describe_accepted`] over an explicit schema document.
///
/// Every subschema that describes the key contributes: `enum` and `const`
/// values are gathered into one "one of …" list (an enum is often a `oneOf` of
/// one-value branches), and every typed subschema adds its types and bounds.
/// `null` is not a value a user can give, so it is left out.
pub fn describe_accepted_in(schema: &J, key: &str) -> String {
    let parts: Vec<&str> = key.split('.').collect();
    let mut leaves = Vec::new();
    collect_leaves(schema, schema, &parts, &mut Vec::new(), &mut leaves);
    let mut choices: Vec<String> = Vec::new();
    let mut shapes: Vec<String> = Vec::new();
    let push = |list: &mut Vec<String>, item: String| {
        if !list.contains(&item) {
            list.push(item);
        }
    };
    for leaf in leaves {
        let listed: Vec<&J> = match (leaf.get("enum"), leaf.get("const")) {
            (Some(J::Array(values)), _) => values.iter().collect(),
            (_, Some(value)) => vec![value],
            _ => Vec::new(),
        };
        if !listed.is_empty() {
            for value in listed.into_iter().filter(|value| !value.is_null()) {
                push(&mut choices, value.to_string());
            }
            continue;
        }
        if let Some(shape) = describe_leaf(leaf) {
            push(&mut shapes, shape);
        }
    }
    let mut described = Vec::new();
    if !choices.is_empty() {
        described.push(format!("one of {}", choices.join(", ")));
    }
    described.extend(shapes);
    if described.is_empty() {
        "a value the configuration schema accepts".to_owned()
    } else {
        described.join(" or ")
    }
}

/// One typed subschema's types and bounds (`an integer from 0 to 10`), or
/// `None` for a subschema that names no writable type (a combinator node, or
/// `null` alone).
fn describe_leaf(leaf: &J) -> Option<String> {
    let mut types = BTreeSet::new();
    leaf_types(leaf, &mut types);
    if types.is_empty() {
        return None;
    }
    // `pattern` and `format` constrain strings; schemars also puts a numeric
    // `format` (`uint64`) on integers, which says nothing a reader needs.
    let text_bound = types.contains(&ValueType::String).then(|| text_bounds(leaf)).flatten();
    let mut text = describe_types(&types.into_iter().collect::<Vec<_>>());
    for bound in [numeric_bounds(leaf), length_bounds(leaf), text_bound].into_iter().flatten() {
        text.push(' ');
        text.push_str(&bound);
    }
    Some(text)
}

/// A schema number as written for a reader: an integral value without a
/// fraction (schemars states integer bounds as floats, `68719476736.0`).
fn schema_number(value: &J) -> Option<String> {
    let number = value.as_f64()?;
    if number.fract() == 0.0 && number.abs() < 9_007_199_254_740_992.0 {
        Some(format!("{}", number as i64))
    } else {
        Some(number.to_string())
    }
}

/// `minimum`/`maximum` and their exclusive forms.
fn numeric_bounds(leaf: &J) -> Option<String> {
    let bound = |inclusive: &str, exclusive: &str| {
        leaf.get(inclusive)
            .and_then(schema_number)
            .map(|n| (n, true))
            .or_else(|| leaf.get(exclusive).and_then(schema_number).map(|n| (n, false)))
    };
    match (
        bound("minimum", "exclusiveMinimum"),
        bound("maximum", "exclusiveMaximum"),
    ) {
        (Some((low, true)), Some((high, true))) => Some(format!("from {low} to {high}")),
        (Some((low, low_inclusive)), Some((high, high_inclusive))) => Some(format!(
            "{} {low} and {} {high}",
            if low_inclusive {
                "of at least"
            } else {
                "greater than"
            },
            if high_inclusive {
                "at most"
            } else {
                "less than"
            }
        )),
        (Some((low, true)), None) => Some(format!("of at least {low}")),
        (Some((low, false)), None) => Some(format!("greater than {low}")),
        (None, Some((high, true))) => Some(format!("of at most {high}")),
        (None, Some((high, false))) => Some(format!("less than {high}")),
        (None, None) => None,
    }
}

/// `minLength`/`maxLength` and `minItems`/`maxItems`.
fn length_bounds(leaf: &J) -> Option<String> {
    for (low, high, unit) in [
        ("minLength", "maxLength", "characters"),
        ("minItems", "maxItems", "items"),
    ] {
        match (
            leaf.get(low).and_then(schema_number),
            leaf.get(high).and_then(schema_number),
        ) {
            (Some(low), Some(high)) => return Some(format!("of {low} to {high} {unit}")),
            (Some(low), None) => return Some(format!("of at least {low} {unit}")),
            (None, Some(high)) => return Some(format!("of at most {high} {unit}")),
            (None, None) => {}
        }
    }
    None
}

/// `pattern` and `format`: schema text, quoted as the schema states it.
fn text_bounds(leaf: &J) -> Option<String> {
    match (
        leaf.get("pattern").and_then(J::as_str),
        leaf.get("format").and_then(J::as_str),
    ) {
        (Some(pattern), _) => Some(format!("matching the pattern {pattern}")),
        (None, Some(format)) => Some(format!("in the {format} format")),
        (None, None) => None,
    }
}

/// `raw` read as a single non-string TOML literal (integer, float, boolean or
/// array), if it is one.
fn toml_literal(raw: &str) -> Option<J> {
    let table: toml::Table = toml::from_str(&format!("v = {raw}")).ok()?;
    if table.len() != 1 {
        return None;
    }
    match table.get("v")? {
        literal @ (toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Array(_)) => serde_json::to_value(literal).ok(),
        toml::Value::String(_) | toml::Value::Datetime(_) | toml::Value::Table(_) => None,
    }
}

/// The value `raw` stands for at a key accepting `types`, if any.
fn interpret(types: &BTreeSet<ValueType>, raw: &str) -> Option<J> {
    if let Some(literal) = toml_literal(raw) {
        let accepted = ValueType::of_value(&literal).is_some_and(|ty| {
            types.contains(&ty) || (ty == ValueType::Integer && types.contains(&ValueType::Number))
        });
        if accepted {
            return Some(literal);
        }
    }
    types.contains(&ValueType::String).then(|| J::String(raw.to_owned()))
}

/// The JSON value `ah config set <key> <raw>` writes, interpreted by the key's
/// schema type and validated against the schema. See the [module docs](self).
pub fn typed_cli_value(key: &str, raw: &str) -> Result<J, CliValueError> {
    let value = match key_shape(key) {
        KeyShape::Undescribed | KeyShape::Untyped => J::String(raw.to_owned()),
        KeyShape::Typed(types) => {
            interpret(&types, raw).ok_or_else(|| CliValueError::WrongType {
                key: key.to_owned(),
                expected: types.into_iter().collect(),
            })?
        }
    };
    let mut document = J::Object(Default::default());
    crate::merge::insert_dotted(&mut document, key, value.clone());
    if !crate::loader::schema_faults(&document).is_empty() {
        return Err(CliValueError::Schema {
            key: key.to_owned(),
            accepts: describe_accepted(key),
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn typed(types: &[ValueType]) -> KeyShape {
        KeyShape::Typed(types.iter().copied().collect())
    }

    /// The walker follows `$ref`, every combinator, nested `properties` and a
    /// map's `additionalProperties`, and reads `type`, `enum` and `const`.
    #[test]
    #[serial_test::parallel(env)]
    fn key_shape_in_follows_refs_combinators_and_maps() {
        let schema = json!({
            "type": "object",
            "properties": {
                "n": { "type": ["integer", "null"] },
                "r": { "anyOf": [{ "$ref": "#/definitions/T" }, { "type": "null" }] },
                "e": { "enum": ["a", "b"] },
                "c": { "const": true },
                "o": { "oneOf": [{ "type": "string" }, { "type": "array" }] },
                "a": { "allOf": [{ "type": "number" }] },
                "m": { "type": "object", "additionalProperties": { "type": "boolean" } },
                "closed": { "type": "object", "additionalProperties": false },
                "any": {},
                "broken": { "$ref": "#/definitions/Missing" },
                "self": { "$ref": "#/properties/self" },
                "loop": { "anyOf": [{ "$ref": "#/properties/loop" }, { "type": "string" }] },
                "tree": { "$ref": "#/definitions/Node" },
            },
            "definitions": {
                "T": { "type": "object", "properties": { "x": { "type": "integer" } } },
                "Node": {
                    "type": "object",
                    "properties": {
                        "leaf": { "type": "boolean" },
                        "child": { "anyOf": [{ "$ref": "#/definitions/Node" }, { "type": "null" }] }
                    }
                }
            }
        });
        let shape = |key: &str| key_shape_in(&schema, key);
        assert_eq!(shape("n"), typed(&[ValueType::Integer]));
        assert_eq!(shape("r.x"), typed(&[ValueType::Integer]));
        assert_eq!(shape("r"), typed(&[ValueType::Object]));
        assert_eq!(shape("e"), typed(&[ValueType::String]));
        assert_eq!(shape("c"), typed(&[ValueType::Boolean]));
        assert_eq!(shape("o"), typed(&[ValueType::String, ValueType::Array]));
        assert_eq!(shape("a"), typed(&[ValueType::Number]));
        assert_eq!(shape("m.anything"), typed(&[ValueType::Boolean]));
        assert_eq!(shape("closed.anything"), KeyShape::Undescribed);
        assert_eq!(shape("any"), KeyShape::Untyped);
        assert_eq!(shape("missing"), KeyShape::Undescribed);
        assert_eq!(shape("n.deeper"), KeyShape::Undescribed);
        assert_eq!(shape("broken"), KeyShape::Undescribed);
        // A `$ref` cycle (directly, or through a combinator) is cut and the
        // walk terminates with what the rest of the schema says.
        assert_eq!(shape("self"), KeyShape::Undescribed);
        assert_eq!(shape("loop"), typed(&[ValueType::String]));
        // A recursive type is followed as deep as the key goes.
        assert_eq!(shape("tree.leaf"), typed(&[ValueType::Boolean]));
        assert_eq!(
            shape("tree.child.child.child.leaf"),
            typed(&[ValueType::Boolean])
        );
        assert_eq!(shape("tree.child.nope"), KeyShape::Undescribed);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn toml_literal_reads_only_single_non_string_literals() {
        assert_eq!(toml_literal("67108864"), Some(json!(67108864)));
        assert_eq!(toml_literal("64_000"), Some(json!(64000)));
        assert_eq!(toml_literal("-3"), Some(json!(-3)));
        assert_eq!(toml_literal("true"), Some(json!(true)));
        assert_eq!(toml_literal("1.5"), Some(json!(1.5)));
        assert_eq!(toml_literal("[\"a\", 'b']"), Some(json!(["a", "b"])));
        assert_eq!(toml_literal("\"quoted\""), None);
        assert_eq!(toml_literal("1979-05-27"), None);
        assert_eq!(toml_literal("{ a = 1 }"), None);
        assert_eq!(toml_literal("abc"), None);
        assert_eq!(toml_literal("True"), None);
        assert_eq!(toml_literal(""), None);
        // A second key smuggled in on another line is not a single literal.
        assert_eq!(toml_literal("1\nw = 2"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn interpret_prefers_the_typed_literal_and_falls_back_to_a_string() {
        let set = |types: &[ValueType]| types.iter().copied().collect::<BTreeSet<_>>();
        let int = set(&[ValueType::Integer]);
        assert_eq!(interpret(&int, "42"), Some(json!(42)));
        assert_eq!(interpret(&int, "-3"), Some(json!(-3)));
        assert_eq!(interpret(&int, "4.2"), None);
        assert_eq!(interpret(&int, "abc"), None);
        assert_eq!(interpret(&int, "true"), None);
        let number = set(&[ValueType::Number]);
        assert_eq!(interpret(&number, "42"), Some(json!(42)));
        assert_eq!(interpret(&number, "4.5"), Some(json!(4.5)));
        assert_eq!(interpret(&number, "nan"), None);
        let boolean = set(&[ValueType::Boolean]);
        assert_eq!(interpret(&boolean, "false"), Some(json!(false)));
        assert_eq!(interpret(&boolean, "yes"), None);
        let array = set(&[ValueType::Array]);
        assert_eq!(interpret(&array, "[1, 2]"), Some(json!([1, 2])));
        assert_eq!(interpret(&array, "1"), None);
        let string = set(&[ValueType::String]);
        assert_eq!(interpret(&string, "42"), Some(json!("42")));
        assert_eq!(interpret(&string, "\"q\""), Some(json!("\"q\"")));
        let either = set(&[ValueType::Integer, ValueType::String]);
        assert_eq!(interpret(&either, "42"), Some(json!(42)));
        assert_eq!(interpret(&either, "x"), Some(json!("x")));
        assert_eq!(interpret(&set(&[ValueType::Object]), "{ a = 1 }"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn errors_name_the_key_and_the_types_but_not_the_value() {
        let error = CliValueError::WrongType {
            key: "k".to_owned(),
            expected: vec![ValueType::Boolean, ValueType::Integer],
        };
        assert_eq!(
            error.to_string(),
            "'k' takes a boolean (true or false) or an integer; the value given is not one"
        );
        assert_eq!(error.key(), "k");
        assert_eq!(error.accepts(), "a boolean (true or false) or an integer");
        let error = CliValueError::Schema {
            key: "s".to_owned(),
            accepts: "one of \"a\"".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "'s' takes one of \"a\"; the value given is not one"
        );
        assert_eq!(
            (error.key(), error.accepts().as_str()),
            ("s", "one of \"a\"")
        );
    }

    /// What a refusal says a key accepts comes from the schema: an enum's
    /// values (gathered across one-value `oneOf` branches and `const`s), a
    /// type with its bounds, a pattern, a length — and `null` never.
    #[test]
    #[serial_test::parallel(env)]
    fn describe_accepted_in_reads_enums_types_and_bounds_from_the_schema() {
        let schema = json!({
            "type": "object",
            "properties": {
                "mode": { "anyOf": [{ "$ref": "#/definitions/Mode" }, { "type": "null" }] },
                "flag": { "const": true },
                "range": {
                    "type": ["integer", "null"],
                    "format": "uint64",
                    "minimum": 0.0,
                    "maximum": 68719476736.0
                },
                "low": { "type": "integer", "minimum": 1 },
                "high": { "type": "number", "exclusiveMaximum": 1.5 },
                "open": { "type": "integer", "exclusiveMinimum": 0, "maximum": 9 },
                "name": { "type": "string", "pattern": "^[a-z]+$" },
                "url": { "type": "string", "format": "uri" },
                "list": { "type": "array", "minItems": 1, "maxItems": 3 },
                "short": { "type": "string", "maxLength": 8 },
                "either": { "anyOf": [{ "type": "boolean" }, { "enum": ["auto", null] }] },
                "nothing": { "type": "null" },
                "untyped": {},
            },
            "definitions": {
                "Mode": { "oneOf": [
                    { "type": "string", "enum": ["dynamic"] },
                    { "type": "string", "enum": ["static"] },
                ] }
            }
        });
        let describe = |key: &str| describe_accepted_in(&schema, key);
        assert_eq!(describe("mode"), "one of \"dynamic\", \"static\"");
        assert_eq!(describe("flag"), "one of true");
        assert_eq!(describe("range"), "an integer from 0 to 68719476736");
        assert_eq!(describe("low"), "an integer of at least 1");
        assert_eq!(describe("high"), "a number less than 1.5");
        assert_eq!(describe("open"), "an integer greater than 0 and at most 9");
        assert_eq!(describe("name"), "a string matching the pattern ^[a-z]+$");
        assert_eq!(describe("url"), "a string in the uri format");
        assert_eq!(
            describe("list"),
            "an array (TOML inline syntax, e.g. [\"a\", \"b\"]) of 1 to 3 items"
        );
        assert_eq!(describe("short"), "a string of at most 8 characters");
        assert_eq!(
            describe("either"),
            "one of \"auto\" or a boolean (true or false)"
        );
        assert_eq!(
            describe("nothing"),
            "a value the configuration schema accepts"
        );
        assert_eq!(
            describe("untyped"),
            "a value the configuration schema accepts"
        );
        assert_eq!(
            describe("missing"),
            "a value the configuration schema accepts"
        );
    }

    /// THE DEFECT: an enum or range refusal of `ah config set` quoted the
    /// value (`{"storage":"ghp_…"} is not valid under any of the schemas…`).
    /// Over the real schema, every refusal — wrong type, enum, range — names
    /// the key and what it accepts, and the value appears nowhere in it.
    #[test]
    #[serial_test::parallel(env)]
    fn refusals_over_the_real_schema_never_quote_the_value() {
        const SECRET: &str = "ghp_SECRETTOKEN123";
        let cases: [(&str, &str, &str); 5] = [
            // (key, value, a phrase the refusal must contain)
            ("plugin-host.max-crashes", SECRET, "takes an integer"),
            ("credentials.storage", SECRET, "takes one of \"plaintext\""),
            (
                "sandbox.mode",
                SECRET,
                "takes one of \"dynamic\", \"static\"",
            ),
            ("default-split-mode", SECRET, "takes one of \"none\""),
            ("plugin-host.memory-max-bytes", "68719476737", "68719476736"),
        ];
        for (key, value, phrase) in cases {
            let error = typed_cli_value(key, value).expect_err("the value must be refused");
            let text = error.to_string();
            assert!(
                !text.contains(value),
                "{key}: the refusal quotes the value: {text}"
            );
            assert!(
                text.contains(&format!("'{key}'")),
                "{key}: the key is named: {text}"
            );
            assert!(text.contains(phrase), "{key}: {phrase:?} is not in: {text}");
            assert_eq!(error.key(), key);
        }
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin options (protocol 1.2; `specs/Plugin-Framework.md` § Plugin Options,
//! PF-AREQ2): the optional `options` array of a plugin manifest, its
//! install-time validation, and the per-value check the host applies when it
//! resolves the configured values.
//!
//! A plugin declares its settings with the fields of an Extension's
//! `[[options]]` (`specs/Extensions.md` § Options & Schema-Driven Dialogs):
//! `key`, `type`, `label`, `description`, `default`, `enum` (for `enum`),
//! `required`, and `schema` (for `json`). The types are `string`, `bool`,
//! `int`, `enum`, `duration` and `json`; `secret-ref` is refused, because a
//! plugin reads a credential only through the `secrets` capability.
//!
//! The values come from the `extensions.<name>.options.<key>` configuration
//! keys. The server projects them, unresolved, into the plugin host's
//! enablement file and sends `plugin/options` ([`PluginOptionsParams`]) when a
//! configuration reload changes them; the host resolves them against the
//! declaration with [`check_option_value`]'s rules (its TypeScript twin is
//! `js-libs/plugin-host/src/plugin-options.ts`), replacing an invalid value by
//! the default and reporting [`PLUGIN_OPTION_INVALID`], and reporting a
//! required option with no value as [`PLUGIN_OPTION_MISSING`].
//!
//! [`PluginOptionsParams`]: crate::messages::PluginOptionsParams

use std::collections::HashSet;

use serde_json::Value;

/// The `plugin/options` method (Core -> Host, protocol 1.2): the resolved
/// option values of one plugin for one tenant changed.
pub const PLUGIN_OPTIONS_METHOD: &str = "plugin/options";

/// Diagnostic code: a configured value does not fit its declaration, so the
/// plugin received the default. The report names the plugin, the key and the
/// scope, never the value.
pub const PLUGIN_OPTION_INVALID: &str = "plugin_option_invalid";

/// Diagnostic code: a `required` option has neither a value nor a default.
/// The plugin still activates and shows its own "not configured" state.
pub const PLUGIN_OPTION_MISSING: &str = "plugin_option_missing";

/// The declared type of a plugin option.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PluginOptionType {
    /// A non-empty string.
    String,
    /// A boolean (`true` / `false`; the strings `"true"` / `"false"` too, as
    /// `ah extensions options --set` stores them).
    Bool,
    /// A 64-bit integer (or a string holding one).
    Int,
    /// One of the declared `enum` values.
    Enum,
    /// An interval in the configuration duration syntax (`45s`, `30m`, `2h`,
    /// `1d`; a bare number is seconds). It reaches the plugin as the string
    /// written.
    Duration,
    /// Any JSON value, validated against the option's `schema` (a JSON Schema,
    /// draft 2020-12) when one is declared.
    Json,
}

impl PluginOptionType {
    /// Every type a plugin manifest may declare.
    pub const ALL: [PluginOptionType; 6] = [
        PluginOptionType::String,
        PluginOptionType::Bool,
        PluginOptionType::Int,
        PluginOptionType::Enum,
        PluginOptionType::Duration,
        PluginOptionType::Json,
    ];

    /// The manifest token for this type.
    pub fn token(self) -> &'static str {
        match self {
            PluginOptionType::String => "string",
            PluginOptionType::Bool => "bool",
            PluginOptionType::Int => "int",
            PluginOptionType::Enum => "enum",
            PluginOptionType::Duration => "duration",
            PluginOptionType::Json => "json",
        }
    }

    /// Parse a manifest token; `None` for any other token, `secret-ref`
    /// included.
    pub fn parse(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.token() == token)
    }
}

/// One validated entry of a manifest's `options` array.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginOptionDecl {
    /// The option key, unique in the manifest: the `<key>` of
    /// `extensions.<name>.options.<key>` and of `ctx.options`.
    pub key: String,
    /// The declared type.
    pub option_type: PluginOptionType,
    /// The settings form's label.
    pub label: Option<String>,
    /// The settings form's help text.
    pub description: Option<String>,
    /// The value used when none is configured, already checked against the
    /// type (and normalized, see [`check_option_value`]).
    pub default: Option<Value>,
    /// The allowed values of an `enum` option.
    pub enum_values: Vec<String>,
    /// Whether a missing value is reported ([`PLUGIN_OPTION_MISSING`]).
    pub required: bool,
    /// The JSON Schema a `json` value must satisfy.
    pub schema: Option<Value>,
}

/// Why a manifest's `options` declaration was rejected at install time. Each
/// variant names the plugin and, past the array itself, the option.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OptionDeclError {
    /// `options` is present but not an array.
    #[error("plugin `{plugin}`: `options` must be an array")]
    NotAnArray { plugin: String },
    /// An entry is not an object or has no non-empty string `key`.
    #[error("plugin `{plugin}`: option #{index} has no non-empty string `key`")]
    MissingKey { plugin: String, index: usize },
    /// Two entries share a key.
    #[error("plugin `{plugin}`: option `{key}` is declared twice")]
    DuplicateKey { plugin: String, key: String },
    /// The entry declares `secret-ref`.
    #[error(
        "plugin `{plugin}`: option `{key}` has type `secret-ref`, which a plugin may not \
         declare; a plugin reads a credential through the `secrets` capability"
    )]
    SecretRef { plugin: String, key: String },
    /// The entry's `type` is missing or unknown.
    #[error(
        "plugin `{plugin}`: option `{key}` has unknown type `{found}` (expected string, bool, \
         int, enum, duration or json)"
    )]
    UnknownType {
        plugin: String,
        key: String,
        found: String,
    },
    /// A field has the wrong JSON type (`label`, `description` or `required`,
    /// or an `enum` that is not an array of strings).
    #[error("plugin `{plugin}`: option `{key}` has a malformed `{field}`")]
    MalformedField {
        plugin: String,
        key: String,
        field: &'static str,
    },
    /// An `enum` option declares no values.
    #[error("plugin `{plugin}`: option `{key}` has type enum but declares no `enum` values")]
    EnumWithoutValues { plugin: String, key: String },
    /// A non-`enum` option declares `enum` values.
    #[error("plugin `{plugin}`: option `{key}` declares `enum` values but its type is not enum")]
    EnumOnNonEnum { plugin: String, key: String },
    /// A non-`json` option declares a `schema`.
    #[error("plugin `{plugin}`: option `{key}` declares a `schema` but its type is not json")]
    SchemaOnNonJson { plugin: String, key: String },
    /// A `json` option's `schema` is not a valid JSON Schema.
    #[error("plugin `{plugin}`: option `{key}` has an invalid `schema`: {reason}")]
    InvalidSchema {
        plugin: String,
        key: String,
        reason: String,
    },
    /// The `default` is not a valid value of the option.
    #[error("plugin `{plugin}`: option `{key}` has an invalid `default`: {reason}")]
    InvalidDefault {
        plugin: String,
        key: String,
        reason: String,
    },
}

/// Parse and validate a manifest's `options` (absent: no options). This is the
/// install-time validation: an unknown type, `secret-ref`, a duplicate key, a
/// malformed field, an `enum` without values, an invalid `schema` or a
/// `default` that is not valid for its type rejects the whole manifest, naming
/// the option.
pub fn declared_options(
    plugin: &str,
    manifest: &Value,
) -> Result<Vec<PluginOptionDecl>, OptionDeclError> {
    let Some(raw) = manifest.get("options") else {
        return Ok(Vec::new());
    };
    let entries = raw.as_array().ok_or_else(|| OptionDeclError::NotAnArray {
        plugin: plugin.to_string(),
    })?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let decl = parse_decl(plugin, index, entry)?;
        if !seen.insert(decl.key.clone()) {
            return Err(OptionDeclError::DuplicateKey {
                plugin: plugin.to_string(),
                key: decl.key,
            });
        }
        out.push(decl);
    }
    Ok(out)
}

fn parse_decl(
    plugin: &str,
    index: usize,
    entry: &Value,
) -> Result<PluginOptionDecl, OptionDeclError> {
    let key = entry
        .get("key")
        .and_then(Value::as_str)
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| OptionDeclError::MissingKey {
            plugin: plugin.to_string(),
            index,
        })?
        .to_string();
    let err_key = || (plugin.to_string(), key.clone());
    let malformed = |field: &'static str| {
        let (plugin, key) = err_key();
        OptionDeclError::MalformedField { plugin, key, field }
    };

    let token = entry.get("type").and_then(Value::as_str).unwrap_or("");
    if token == "secret-ref" {
        let (plugin, key) = err_key();
        return Err(OptionDeclError::SecretRef { plugin, key });
    }
    let option_type = PluginOptionType::parse(token).ok_or_else(|| {
        let (plugin, key) = err_key();
        OptionDeclError::UnknownType {
            plugin,
            key,
            found: entry.get("type").map_or_else(
                || "(none)".to_string(),
                |t| match t {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                },
            ),
        }
    })?;

    let optional_string = |field: &'static str| -> Result<Option<String>, OptionDeclError> {
        match entry.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(malformed(field)),
        }
    };
    let label = optional_string("label")?;
    let description = optional_string("description")?;
    let required = match entry.get("required") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(malformed("required")),
    };
    let enum_values = match entry.get("enum") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| v.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| malformed("enum"))?,
        Some(_) => return Err(malformed("enum")),
    };
    if option_type == PluginOptionType::Enum && enum_values.is_empty() {
        let (plugin, key) = err_key();
        return Err(OptionDeclError::EnumWithoutValues { plugin, key });
    }
    if option_type != PluginOptionType::Enum && !enum_values.is_empty() {
        let (plugin, key) = err_key();
        return Err(OptionDeclError::EnumOnNonEnum { plugin, key });
    }
    let schema = match entry.get("schema") {
        None | Some(Value::Null) => None,
        Some(schema) => {
            if option_type != PluginOptionType::Json {
                let (plugin, key) = err_key();
                return Err(OptionDeclError::SchemaOnNonJson { plugin, key });
            }
            if let Err(reason) = jsonschema::draft202012::new(schema)
                .map_err(|error| error.to_string())
                .and_then(|_| check_schema_patterns(schema))
            {
                let (plugin, key) = err_key();
                return Err(OptionDeclError::InvalidSchema {
                    plugin,
                    key,
                    reason,
                });
            }
            Some(schema.clone())
        }
    };

    let mut decl = PluginOptionDecl {
        key: key.clone(),
        option_type,
        label,
        description,
        default: None,
        enum_values,
        required,
        schema,
    };
    if let Some(raw_default) = entry.get("default").filter(|v| !v.is_null()) {
        let normalized = check_option_value(&decl, raw_default).map_err(|reason| {
            let (plugin, key) = err_key();
            OptionDeclError::InvalidDefault {
                plugin,
                key,
                reason,
            }
        })?;
        decl.default = Some(normalized);
    }
    Ok(decl)
}

/// Check one value against its declaration and return it normalized: a `bool`
/// or `int` written as a string (`ah extensions options --set` stores every
/// value as a string) becomes a JSON boolean or number, and a `json` value
/// written as a string holding JSON is parsed when the string itself does not
/// satisfy the schema. Every other accepted value is returned unchanged; in
/// particular a `duration` stays the string as written. The error says why,
/// without quoting the value, so a caller can report it without leaking a
/// value that should not have been there.
pub fn check_option_value(decl: &PluginOptionDecl, value: &Value) -> Result<Value, String> {
    match decl.option_type {
        PluginOptionType::String => match value {
            Value::String(s) if !s.is_empty() => Ok(value.clone()),
            Value::String(_) => Err("a string option must not be empty".to_string()),
            _ => Err("not a string".to_string()),
        },
        PluginOptionType::Bool => match value {
            Value::Bool(_) => Ok(value.clone()),
            Value::String(s) if s == "true" => Ok(Value::Bool(true)),
            Value::String(s) if s == "false" => Ok(Value::Bool(false)),
            _ => Err("not a boolean".to_string()),
        },
        PluginOptionType::Int => match value {
            Value::Number(n) if n.is_i64() => Ok(value.clone()),
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| "not an integer".to_string()),
            _ => Err("not an integer".to_string()),
        },
        PluginOptionType::Enum => match value {
            Value::String(s) if decl.enum_values.iter().any(|v| v == s) => Ok(value.clone()),
            _ => Err(format!(
                "not one of the enum values [{}]",
                decl.enum_values.join(", ")
            )),
        },
        PluginOptionType::Duration => match value {
            Value::String(s) => ah_config_types::duration::parse_config_duration(s)
                .map(|_| value.clone())
                .map_err(|e| format!("not a duration: {e}")),
            _ => Err("not a duration string (write it quoted, e.g. \"30m\")".to_string()),
        },
        PluginOptionType::Json => {
            let Some(schema) = &decl.schema else {
                return Ok(value.clone());
            };
            // A hand-built declaration may not have passed `declared_options`;
            // a pattern that would backtrack is refused before any value meets it.
            check_schema_patterns(schema)
                .map_err(|e| format!("the option's schema does not compile: {e}"))?;
            let validator = jsonschema::draft202012::new(schema)
                .map_err(|e| format!("the option's schema does not compile: {e}"))?;
            if validator.is_valid(value) {
                return Ok(value.clone());
            }
            if let Value::String(text) = value {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if validator.is_valid(&parsed) {
                        return Ok(parsed);
                    }
                }
            }
            Err("does not satisfy the option's schema".to_string())
        }
    }
}

/// The strings of an option `value` that its declaration marks as naming a
/// repository by forge URL (protocol 1.7, `repositories.read`; the marking
/// decided 2026-11-30 by the operator): the string values at the places of a
/// `json` option's `schema` that carry `"format": "repository-url"`
/// ([`crate::repositories::REPOSITORY_URL_FORMAT`]). The walk follows
/// `properties`, `additionalProperties` (not for an object whose schema has
/// `patternProperties`), `items` and `prefixItems`, and also takes a marked
/// `anyOf` / `oneOf` / `allOf` branch; `$ref` is not followed. `value` should be the value
/// [`check_option_value`] accepted. A declaration of another type has no
/// schema and names no repository.
pub fn repository_url_values(decl: &PluginOptionDecl, value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if decl.option_type == PluginOptionType::Json {
        if let Some(schema) = &decl.schema {
            collect_repository_urls(schema, value, &mut out);
        }
    }
    out
}

fn collect_repository_urls(schema: &Value, value: &Value, out: &mut Vec<String>) {
    let Some(schema) = schema.as_object() else {
        return;
    };
    if schema.get("format").and_then(Value::as_str)
        == Some(crate::repositories::REPOSITORY_URL_FORMAT)
    {
        if let Value::String(url) = value {
            out.push(url.clone());
        }
    }
    for branch in ["anyOf", "oneOf", "allOf"] {
        for sub in schema.get(branch).and_then(Value::as_array).into_iter().flatten() {
            collect_repository_urls(sub, value, out);
        }
    }
    match value {
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            for (key, item) in object {
                if let Some(sub) = properties.and_then(|p| p.get(key)) {
                    collect_repository_urls(sub, item, out);
                    continue;
                }
                // A key `patternProperties` may govern is not walked: telling
                // which pattern matches would need the pattern's regular
                // expression, and a field that is not surely marked must not
                // name a repository.
                if schema.contains_key("patternProperties") {
                    continue;
                }
                if let Some(sub) = schema.get("additionalProperties") {
                    collect_repository_urls(sub, item, out);
                }
            }
        }
        Value::Array(items) => {
            let prefix = schema.get("prefixItems").and_then(Value::as_array);
            for (index, item) in items.iter().enumerate() {
                match prefix.and_then(|p| p.get(index)) {
                    Some(sub) => collect_repository_urls(sub, item, out),
                    None => {
                        if let Some(sub) = schema.get("items") {
                            collect_repository_urls(sub, item, out);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// The most compiled program a schema pattern may need, in bytes (the `regex`
/// crate's limit on one compiled pattern; its default is 10 MiB).
const MAX_PATTERN_PROGRAM_BYTES: usize = 1 << 20;

/// Check that every regular expression in a `json` option's schema runs in
/// linear time: each `pattern` and each `patternProperties` key must compile
/// with the `regex` crate, which has no backreferences or lookaround and
/// matches in time linear in the input (https://docs.rs/regex/1/regex/#untrusted-input).
///
/// Why: the schema is the plugin author's, the values it checks are a tenant's
/// (`extensions.<name>.options.<key>`). `jsonschema` runs a pattern on
/// `fancy-regex`, which hands a pattern without backreferences or lookaround to
/// `regex` whole and backtracks only for the others, so refusing those at
/// install leaves only linear-time matching. The plugin host's TypeScript twin
/// (`js-libs/plugin-host/src/plugin-options.ts`, `linearRegExp`) runs patterns
/// on RE2JS, which refuses the same constructs, so both sides install the same
/// manifests. A pattern is checked here as written (ECMA-262 syntax); RE2 and
/// `regex` read the common subset JSON Schema recommends
/// (https://json-schema.org/understanding-json-schema/reference/regular_expressions)
/// alike.
///
/// The walk follows the schema keywords: the values of `properties`, `$defs`,
/// `definitions`, `dependentSchemas` and `patternProperties` are subschemas
/// (their keys are names, `patternProperties`' keys are patterns), and `const`,
/// `enum`, `examples` and `default` hold instance data, not schemas.
pub fn check_schema_patterns(schema: &Value) -> Result<(), String> {
    fn compile(pattern: &str) -> Result<(), String> {
        regex::RegexBuilder::new(pattern)
            .size_limit(MAX_PATTERN_PROGRAM_BYTES)
            .build()
            .map(|_| ())
            .map_err(|e| {
                format!(
                    "pattern `{pattern}` is not a linear-time regular expression \
                     (no backreferences, lookaround or oversized repetition): {e}"
                )
            })
    }
    fn walk(schema: &Value) -> Result<(), String> {
        match schema {
            Value::Object(map) => {
                for (keyword, value) in map {
                    match (keyword.as_str(), value) {
                        ("pattern", Value::String(pattern)) => compile(pattern)?,
                        ("patternProperties", Value::Object(by_pattern)) => {
                            for (pattern, sub) in by_pattern {
                                compile(pattern)?;
                                walk(sub)?;
                            }
                        }
                        (
                            "properties" | "$defs" | "definitions" | "dependentSchemas",
                            Value::Object(by_name),
                        ) => {
                            for sub in by_name.values() {
                                walk(sub)?;
                            }
                        }
                        ("const" | "enum" | "examples" | "default", _) => {}
                        (_, sub) => walk(sub)?,
                    }
                }
                Ok(())
            }
            Value::Array(items) => items.iter().try_for_each(walk),
            _ => Ok(()),
        }
    }
    walk(schema)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decls(options: Value) -> Result<Vec<PluginOptionDecl>, OptionDeclError> {
        declared_options(
            "p",
            &json!({ "id": "p", "version": "1", "options": options }),
        )
    }

    #[test]
    fn absent_options_declare_nothing() {
        assert_eq!(declared_options("p", &json!({ "id": "p" })), Ok(Vec::new()));
    }

    #[test]
    fn every_type_parses_and_secret_ref_does_not() {
        for t in PluginOptionType::ALL {
            assert_eq!(PluginOptionType::parse(t.token()), Some(t));
        }
        assert_eq!(PluginOptionType::parse("secret-ref"), None);
        assert_eq!(PluginOptionType::parse("float"), None);
    }

    #[test]
    fn values_are_normalized_by_type() {
        let int = &decls(json!([{ "key": "n", "type": "int" }])).unwrap()[0];
        assert_eq!(check_option_value(int, &json!("42")), Ok(json!(42)));
        assert!(check_option_value(int, &json!(1.5)).is_err());
        let b = &decls(json!([{ "key": "b", "type": "bool" }])).unwrap()[0];
        assert_eq!(check_option_value(b, &json!("false")), Ok(json!(false)));
        assert!(check_option_value(b, &json!("yes")).is_err());
        let d = &decls(json!([{ "key": "d", "type": "duration" }])).unwrap()[0];
        assert_eq!(check_option_value(d, &json!("10m")), Ok(json!("10m")));
        assert!(check_option_value(d, &json!("1h30m")).is_err());
        assert!(check_option_value(d, &json!(600)).is_err());
    }

    #[test]
    fn a_pattern_only_a_backtracking_engine_runs_is_refused_at_install() {
        for pattern in ["^(a)\\1$", "^(?=a)a$", "^(?!b)a$", "(?<=a)b"] {
            let err = decls(json!([{
                "key": "k", "type": "json",
                "schema": { "type": "string", "pattern": pattern }
            }]))
            .expect_err(pattern);
            assert!(
                matches!(&err, OptionDeclError::InvalidSchema { key, reason, .. }
                    if key == "k" && reason.contains("linear-time")),
                "{pattern}: {err:?}"
            );
        }
        // patternProperties keys and nested subschemas are patterns too.
        assert!(
            decls(json!([{
                "key": "k", "type": "json",
                "schema": { "type": "object", "patternProperties": { "^(x)\\1": {} } }
            }]))
            .is_err()
        );
        assert!(decls(json!([{
            "key": "k", "type": "json",
            "schema": { "$defs": { "n": { "pattern": "(?=x)" } }, "items": { "$ref": "#/$defs/n" } }
        }]))
        .is_err());
        // Instance data is not a pattern, and a property may be named `pattern`.
        assert!(decls(json!([{
            "key": "k", "type": "json",
            "schema": {
                "const": { "pattern": "(?=x)" },
                "properties": { "pattern": { "type": "string", "pattern": "^[a-z]+\\/\\d{2,4}$" } }
            }
        }]))
        .is_ok());
    }

    #[test]
    fn a_catastrophic_pattern_runs_in_linear_time_over_a_value() {
        // `^(a+)+$` has no backreference or lookaround, so it installs, and
        // matching it is linear: no exponential blow-up on "aaa…a!".
        let decl = &decls(json!([{
            "key": "names", "type": "json",
            "schema": { "type": "array", "items": { "type": "string", "pattern": "^(a+)+$" } }
        }]))
        .unwrap()[0];
        assert!(check_option_value(decl, &json!(["aaaa"])).is_ok());
        let evil = format!("{}!", "a".repeat(100_000));
        let started = std::time::Instant::now();
        assert!(check_option_value(decl, &json!([evil])).is_err());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }
}

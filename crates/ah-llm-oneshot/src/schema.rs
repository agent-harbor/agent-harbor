// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The answer's JSON Schema: the subset a caller may use, and the validation
//! every JSON answer passes, whichever agent gave it
//! (specs/One-Shot-LLM-Calls.md § Inputs, `answer`, and § The launch, "The
//! answer form").

use serde_json::Value;

/// The largest schema a call accepts, serialized (§ Inputs: "at most 4 KiB").
pub const MAX_SCHEMA_BYTES: usize = 4096;

/// The types a schema may use (§ Inputs).
const TYPES: &[&str] = &["object", "string", "number", "boolean", "array"];

/// The keywords a schema may use: the types' own structure, `enum` on a
/// string, and annotations. Anything else (`$ref`, `oneOf`, `pattern`, …) is
/// refused, so that every agent's schema option and the validation here read
/// the schema the same way.
const KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "additionalProperties",
    "description",
    "title",
];

/// A checked answer schema with its compiled validator.
#[derive(Clone)]
pub struct AnswerSchema {
    schema: Value,
    text: String,
}

impl std::fmt::Debug for AnswerSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnswerSchema").field("schema", &self.text).finish()
    }
}

impl AnswerSchema {
    /// Check `schema` against the subset and the size limit.
    pub fn new(schema: Value) -> Result<Self, String> {
        let text = serde_json::to_string(&schema).map_err(|error| error.to_string())?;
        if text.len() > MAX_SCHEMA_BYTES {
            return Err(format!(
                "the answer schema is {} bytes; at most {MAX_SCHEMA_BYTES} are allowed",
                text.len()
            ));
        }
        check_node(&schema, "#")?;
        jsonschema::validator_for(&schema)
            .map_err(|error| format!("the answer schema does not compile: {error}"))?;
        Ok(Self { schema, text })
    }

    /// The schema as compact JSON text, for an agent's schema option.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The schema value.
    pub fn value(&self) -> &Value {
        &self.schema
    }

    /// Whether `answer` matches; the violations, one per line, when not.
    pub fn validate(&self, answer: &Value) -> Result<(), String> {
        let validator = jsonschema::validator_for(&self.schema)
            .map_err(|error| format!("the answer schema does not compile: {error}"))?;
        let violations: Vec<String> = validator
            .iter_errors(answer)
            .map(|error| format!("{}: {error}", error.instance_path))
            .collect();
        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations.join("\n"))
        }
    }
}

/// Check one schema node and its children against the subset.
fn check_node(node: &Value, at: &str) -> Result<(), String> {
    let Value::Object(map) = node else {
        return Err(format!("{at}: a schema node must be an object"));
    };
    for key in map.keys() {
        if !KEYWORDS.contains(&key.as_str()) {
            return Err(format!("{at}: the keyword `{key}` is not allowed"));
        }
    }
    let kind = match map.get("type") {
        Some(Value::String(kind)) if TYPES.contains(&kind.as_str()) => kind.as_str(),
        Some(other) => return Err(format!("{at}: `type` {other} is not allowed")),
        None => return Err(format!("{at}: every node needs a `type`")),
    };
    if map.contains_key("enum") && kind != "string" {
        return Err(format!("{at}: `enum` is allowed only on a string"));
    }
    if let Some(Value::Object(properties)) = map.get("properties") {
        for (name, child) in properties {
            check_node(child, &format!("{at}/properties/{name}"))?;
        }
    }
    if let Some(items) = map.get("items") {
        check_node(items, &format!("{at}/items"))?;
    }
    Ok(())
}

/// The first JSON value in an agent's answer text.
///
/// A model asked for JSON sometimes wraps it in a Markdown fence or a
/// sentence; the value is taken where it starts. `None` when the text holds
/// no JSON value.
pub fn json_in_text(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    trimmed
        .char_indices()
        .filter(|(_, c)| *c == '{' || *c == '[')
        .find_map(|(at, _)| {
            serde_json::Deserializer::from_str(&trimmed[at..])
                .into_iter::<Value>()
                .next()
                .and_then(Result::ok)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn router_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["manager", "web_chat"]},
                "reason": {"type": "string"}
            },
            "required": ["kind", "reason"],
            "additionalProperties": false
        })
    }

    /// The subset's types and keywords are accepted, and an answer is checked
    /// against them.
    #[test]
    #[serial_test::parallel(env)]
    fn a_subset_schema_validates_answers() {
        let schema = AnswerSchema::new(router_schema()).expect("the router's schema is allowed");
        assert!(schema.validate(&json!({"kind": "manager", "reason": "x"})).is_ok());
        let violations = schema
            .validate(&json!({"kind": "elsewhere", "reason": "x"}))
            .expect_err("an enum outside the list is refused");
        assert!(violations.contains("/kind"), "{violations}");
        assert!(schema.validate(&json!({"kind": "manager"})).is_err());
        let corrections = json!({
            "type": "array",
            "items": {"type": "object", "properties": {
                "from": {"type": "string"}, "to": {"type": "string"},
                "confidence": {"type": "number"}, "applied": {"type": "boolean"}
            }}
        });
        AnswerSchema::new(corrections).expect("arrays, numbers and booleans are allowed");
    }

    /// Keywords and types outside the subset, `enum` off a string, and a
    /// schema over 4 KiB are refused.
    #[test]
    #[serial_test::parallel(env)]
    fn schemas_outside_the_subset_are_refused() {
        let refused = [
            json!({"type": "object", "properties": {"a": {"$ref": "#"}}}),
            json!({"type": "integer"}),
            json!({"type": "number", "enum": [1, 2]}),
            json!({"type": "string", "pattern": "^a"}),
            json!({"properties": {}}),
            json!({"type": ["string", "null"]}),
        ];
        for schema in refused {
            assert!(
                AnswerSchema::new(schema.clone()).is_err(),
                "{schema} is refused"
            );
        }
        let long = "x".repeat(MAX_SCHEMA_BYTES);
        let error = AnswerSchema::new(json!({"type": "string", "description": long}))
            .expect_err("a schema over 4 KiB is refused");
        assert!(error.contains("at most 4096"), "{error}");
    }

    /// JSON is found bare, fenced or after a sentence; text with none gives
    /// `None`.
    #[test]
    #[serial_test::parallel(env)]
    fn json_is_found_in_answer_text() {
        assert_eq!(json_in_text(" {\"a\":1}\n"), Some(json!({"a": 1})));
        assert_eq!(
            json_in_text("```json\n{\"a\": [1, 2]}\n```"),
            Some(json!({"a": [1, 2]}))
        );
        assert_eq!(
            json_in_text("Here it is: {\"kind\":\"manager\"} — done."),
            Some(json!({"kind": "manager"}))
        );
        // A repeated answer (agy printed one per turn against a stub) gives
        // the first.
        assert_eq!(
            json_in_text("{\"n\":1}\n{\"n\":1}\n"),
            Some(json!({"n": 1}))
        );
        assert_eq!(json_in_text("no json here"), None);
    }
}

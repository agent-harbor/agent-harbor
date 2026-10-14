// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The published protocol schema and validators over its definitions.
//!
//! The schema text is `specs/Schemas/project-materializer.v1.schema.json`,
//! embedded at build time, so the published contract and the one the client
//! enforces are the same bytes. Each request and response is a definition
//! (`$defs/plan_request`, …); [`validate`] checks a document against exactly
//! the definition of its operation and direction, not against the permissive
//! root.

use crate::protocol::Operation;
use serde_json::Value;
use std::sync::OnceLock;

/// The raw schema text.
pub const SCHEMA_V1_JSON: &str =
    include_str!("../../../specs/Schemas/project-materializer.v1.schema.json");

/// Which way a document travels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Preparer to materializer.
    Request,
    /// Materializer to preparer.
    Response,
}

/// A definition of the schema a document is validated against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Definition {
    /// An operation's request or successful response.
    Message(Operation, Direction),
    /// Any operation's error response.
    ErrorResponse,
}

impl Definition {
    /// The definition's name under `$defs`.
    pub fn name(self) -> String {
        match self {
            Definition::Message(op, Direction::Request) => format!("{op}_request"),
            Definition::Message(op, Direction::Response) => format!("{op}_response"),
            Definition::ErrorResponse => "error_response".to_string(),
        }
    }

    /// Every definition, for sweeping tests.
    pub fn all() -> Vec<Definition> {
        let mut all: Vec<Definition> = Operation::ALL
            .into_iter()
            .flat_map(|op| {
                [
                    Definition::Message(op, Direction::Request),
                    Definition::Message(op, Direction::Response),
                ]
            })
            .collect();
        all.push(Definition::ErrorResponse);
        all
    }
}

/// The schema as a JSON value.
pub fn schema_value() -> &'static Value {
    static VALUE: OnceLock<Value> = OnceLock::new();
    VALUE.get_or_init(|| {
        serde_json::from_str(SCHEMA_V1_JSON).expect("embedded materializer schema is valid JSON")
    })
}

/// A validator for one definition: the whole schema document with its root
/// narrowed to a `$ref` to that definition, so every internal reference still
/// resolves within the same document.
fn validator(definition: Definition) -> jsonschema::Validator {
    let mut schema = schema_value().clone();
    let root = schema.as_object_mut().expect("schema root is an object");
    root.remove("anyOf");
    root.insert(
        "$ref".to_string(),
        Value::String(format!("#/$defs/{}", definition.name())),
    );
    jsonschema::validator_for(&schema).expect("embedded materializer schema compiles")
}

fn cached_validator(definition: Definition) -> &'static jsonschema::Validator {
    static CACHE: OnceLock<std::collections::HashMap<String, jsonschema::Validator>> =
        OnceLock::new();
    let cache = CACHE.get_or_init(|| {
        Definition::all()
            .into_iter()
            .map(|definition| (definition.name(), validator(definition)))
            .collect()
    });
    cache.get(&definition.name()).expect("every definition is cached")
}

/// Validate `document` against `definition`. Returns every violation.
pub fn validate(definition: Definition, document: &Value) -> Result<(), Vec<String>> {
    let errors: Vec<String> = cached_validator(definition)
        .iter_errors(document)
        .map(|error| format!("{} (at {})", error, error.instance_path))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Validate a response document: against the operation's response definition
/// when it carries a `result`, and against the error definition otherwise.
pub fn validate_response(operation: Operation, document: &Value) -> Result<(), Vec<String>> {
    if document.get("error").is_some() {
        validate(Definition::ErrorResponse, document)
    } else {
        validate(
            Definition::Message(operation, Direction::Response),
            document,
        )
    }
}

/// Validate `config` against a materializer's published `config_schema`.
pub fn validate_config(config_schema: &Value, config: &Value) -> Result<(), Vec<String>> {
    let validator = jsonschema::validator_for(config_schema).map_err(|error| {
        vec![format!(
            "the materializer's config_schema is invalid: {error}"
        )]
    })?;
    let errors: Vec<String> = validator
        .iter_errors(config)
        .map(|error| format!("{} (at {})", error, error.instance_path))
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

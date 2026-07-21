// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared Plugin Protocol JSON Schema and a validator over it.
//!
//! The exact same schema text is consumed by the JavaScript Plugin Host (the
//! producer) and this crate (the core-side consumer), so a contract change fails
//! loudly on **both** sides of every seam. The schema deliberately allows
//! additional properties on message params so unknown fields survive.

use serde_json::Value;

/// The raw shared JSON Schema text, embedded at build time.
///
/// This is the identical file the JS Plugin Host validates against
/// (`js-libs/plugin-host` imports it by relative path), so producer and consumer
/// share one source of truth.
pub const SCHEMA_JSON: &str = include_str!("../schemas/plugin-protocol.schema.json");

/// The schema parsed as a `serde_json::Value`.
pub fn schema_value() -> Value {
    serde_json::from_str(SCHEMA_JSON).expect("embedded plugin-protocol schema is valid JSON")
}

/// Build a compiled validator for the shared schema.
pub fn validator() -> jsonschema::Validator {
    jsonschema::validator_for(&schema_value()).expect("embedded plugin-protocol schema compiles")
}

/// Validate a single protocol message against the shared schema.
///
/// Returns `Ok(())` when valid, or the collected validation error strings.
pub fn validate(instance: &Value) -> Result<(), Vec<String>> {
    let validator = validator();
    let errors: Vec<String> = validator.iter_errors(instance).map(|e| e.to_string()).collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Canonical JSON and content addresses.
//!
//! A resolution snapshot is content-addressed: its `id` is `sha256:<hex>` of
//! the canonical JSON of the snapshot without the `id` field. Canonical here
//! means object keys sorted by their UTF-8 bytes, no insignificant whitespace,
//! and `serde_json`'s number and string rendering — the subset of
//! [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) the protocol's documents
//! need (they carry no floating-point numbers). The preparer recomputes the
//! address of every snapshot it is given, so a materializer cannot hand `plan`
//! a snapshot whose content differs from the one `resolve` returned.

use crate::protocol::ResolutionSnapshot;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// `value` rendered canonically.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// `sha256:<hex>` of `bytes`.
pub fn sha256_address(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// The content address a snapshot with these fields must carry.
pub fn snapshot_id(
    materializer: &str,
    source: &crate::protocol::ResolvedSource,
    data: &Value,
) -> String {
    let body = serde_json::json!({
        "materializer": materializer,
        "source": source,
        "data": data,
    });
    sha256_address(canonical_json(&body).as_bytes())
}

/// Whether `snapshot.id` is the content address of its fields.
pub fn snapshot_id_matches(snapshot: &ResolutionSnapshot) -> bool {
    snapshot.id == snapshot_id(&snapshot.materializer, &snapshot.source, &snapshot.data)
}

/// The content address of a plan (used to bind an invocation key to the plan
/// it authorized).
pub fn plan_digest(plan: &crate::protocol::Plan) -> String {
    let value = serde_json::to_value(plan).expect("a plan serializes");
    sha256_address(canonical_json(&value).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Key order and whitespace do not change the canonical form; values do.
    #[test]
    fn canonical_form_ignores_key_order_only() {
        let a = json!({"b": [1, {"y": "2", "x": null}], "a": true});
        let b: Value = serde_json::from_str(r#"{ "a" : true, "b": [1, {"x": null, "y": "2"}] }"#)
            .expect("parse");
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(
            canonical_json(&a),
            r#"{"a":true,"b":[1,{"x":null,"y":"2"}]}"#
        );
        let c = json!({"a": true, "b": [{"x": null, "y": "2"}, 1]});
        assert_ne!(
            canonical_json(&a),
            canonical_json(&c),
            "array order is significant"
        );
    }
}

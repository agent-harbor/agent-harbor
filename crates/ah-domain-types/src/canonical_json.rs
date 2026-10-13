// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The JSON Canonicalization Scheme (JCS), [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785).
//!
//! A canonical form makes a JSON document's digest a property of its *content*:
//! two documents that differ only in key order or insignificant whitespace have
//! the same canonical bytes, and therefore the same digest. The sandbox spec
//! (`specs/Sandboxing/Sandbox-Spec.md` § Crossing process boundaries) and the
//! profile catalog's normalized revisions
//! (`specs/Sandboxing/Sandbox-Profile-Catalog.md` § Resolution) are digested this
//! way.
//!
//! The rules implemented here, each from RFC 8785 §3.2:
//!
//! - **Whitespace** — none between tokens (§3.2.1).
//! - **Literals** — `null`, `true`, `false` as is (§3.2.2.1).
//! - **Strings** — the ECMAScript `JSON.stringify` escaping: `\"`, `\\`, the five
//!   short control escapes `\b \f \n \r \t`, every other code point below
//!   U+0020 as a lowercase `\u00xx`, and everything else (including `/` and
//!   non-ASCII) written literally (§3.2.2.2).
//! - **Numbers** — the ECMAScript `Number.prototype.toString` rendering of the
//!   IEEE-754 double (§3.2.2.3, which defers to ECMA-262 §7.1.12.1).
//! - **Object keys** — sorted by their **UTF-16 code units**, not by UTF-8 bytes
//!   or code points (§3.2.3). The two orders differ for keys outside the Basic
//!   Multilingual Plane: U+1F600 (UTF-16 `D83D DE00`) sorts *before* U+FB33.
//!
//! # Integers beyond 2^53
//!
//! RFC 8785 treats every number as an IEEE-754 double (it builds on I-JSON,
//! [RFC 7493 §2.2](https://www.rfc-editor.org/rfc/rfc7493#section-2.2)). An
//! integer whose magnitude exceeds 2^53 has no exact double, so two different
//! integers would canonicalize — and digest — identically. Rather than let a
//! digest silently stop discriminating, [`canonicalize`] refuses such a
//! document. Producers of digested documents keep their integers in range (the
//! sandbox spec's byte sizes are capped at 2^53 − 1 for exactly this reason).
//!
//! # Input is a parsed value
//!
//! [`canonicalize`] renders a [`serde_json::Value`]; it does not read JSON text.
//! Note that serde_json's default float reader is not correctly rounded (without
//! its `float_roundtrip` feature it can read a decimal as a neighbouring
//! double). The documents digested in this workspace carry integers only, which
//! serde_json reads exactly.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest as _, Sha256};

/// The largest integer magnitude a double represents exactly (2^53).
pub const MAX_EXACT_INTEGER: u64 = 1 << 53;

/// Why a document has no canonical form.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CanonicalJsonError {
    /// An integer outside ±2^53, which RFC 8785 cannot represent exactly.
    IntegerOutOfRange {
        /// The JSON pointer of the offending number.
        pointer: String,
    },
}

impl std::fmt::Display for CanonicalJsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IntegerOutOfRange { pointer } => write!(
                f,
                "the integer at {pointer:?} exceeds 2^53 and has no exact RFC 8785 canonical form"
            ),
        }
    }
}

impl std::error::Error for CanonicalJsonError {}

/// The RFC 8785 canonical form of `value`.
pub fn canonicalize(value: &Value) -> Result<String, CanonicalJsonError> {
    let mut out = String::new();
    write_value(value, &mut out, &mut String::new())?;
    Ok(out)
}

/// `sha256:<lowercase hex>` of the canonical form of `value`.
pub fn sha256_digest(value: &Value) -> Result<String, CanonicalJsonError> {
    Ok(sha256_address(canonicalize(value)?.as_bytes()))
}

/// `sha256:<lowercase hex>` of `bytes`.
pub fn sha256_address(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in digest {
        // Writing to a String cannot fail.
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn write_value(
    value: &Value,
    out: &mut String,
    pointer: &mut String,
) -> Result<(), CanonicalJsonError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => write_number(number, out, pointer)?,
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                let mark = pointer.len();
                let _ = write!(pointer, "/{index}");
                write_value(item, out, pointer)?;
                pointer.truncate(mark);
            }
            out.push(']');
        }
        Value::Object(map) => {
            // §3.2.3: sort by UTF-16 code units. `encode_utf16` yields exactly
            // the code-unit sequence ECMAScript compares.
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(key, out);
                out.push(':');
                let mark = pointer.len();
                pointer.push('/');
                // RFC 6901 escaping, so the error names the key unambiguously.
                pointer.push_str(&key.replace('~', "~0").replace('/', "~1"));
                write_value(&map[key], out, pointer)?;
                pointer.truncate(mark);
            }
            out.push('}');
        }
    }
    Ok(())
}

/// ECMAScript `JSON.stringify` string escaping (RFC 8785 §3.2.2.2).
fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_number(
    number: &serde_json::Number,
    out: &mut String,
    pointer: &str,
) -> Result<(), CanonicalJsonError> {
    let out_of_range = || CanonicalJsonError::IntegerOutOfRange {
        pointer: pointer.to_string(),
    };
    if let Some(unsigned) = number.as_u64() {
        if unsigned > MAX_EXACT_INTEGER {
            return Err(out_of_range());
        }
        let _ = write!(out, "{unsigned}");
        return Ok(());
    }
    if let Some(signed) = number.as_i64() {
        if signed.unsigned_abs() > MAX_EXACT_INTEGER {
            return Err(out_of_range());
        }
        let _ = write!(out, "{signed}");
        return Ok(());
    }
    // serde_json never holds a non-finite float, so `as_f64` on a non-integer
    // Number is always `Some` and finite.
    let float = number.as_f64().unwrap_or(0.0);
    out.push_str(&ecmascript_number_to_string(float));
    Ok(())
}

/// ECMA-262 `Number::toString(x)` for a finite double
/// (<https://tc39.es/ecma262/#sec-numeric-types-number-tostring>).
///
/// Rust's `{:e}` formatting yields the *shortest* digit string that round-trips
/// (the same `k` the ECMAScript algorithm selects), so only the placement of
/// the decimal point and the exponent notation have to be reproduced here.
pub fn ecmascript_number_to_string(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        // -0 renders as "0"; non-finite values cannot occur in serde_json.
        return "0".to_string();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let magnitude = value.abs();
    let shortest = format!("{:e}", magnitude);
    // ECMA-262 picks, among the shortest digit strings that round-trip, the one
    // closest to the exact value, and on a tie the even one. Rust's shortest
    // formatting agrees except on exact ties (1424953923781206.25 renders as
    // `…206.3`, ECMAScript as `…206.2`). Rust's fixed-precision formatting
    // rounds the exact binary value half-to-even, so re-render at the same
    // digit count and keep that when it still round-trips.
    let shortest_digits = shortest.split('e').next().unwrap_or("").replace('.', "").len();
    let nearest = format!("{:.*e}", shortest_digits.saturating_sub(1), magnitude);
    let scientific = if nearest.parse::<f64>().ok() == Some(magnitude) {
        nearest
    } else {
        shortest
    };
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((scientific.as_str(), "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().unwrap_or(0);
    // ECMA-262 names: k digits, decimal point after the n-th digit.
    let k = digits.len() as i32;
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        let (int, frac) = digits.split_at(n as usize);
        format!("{int}.{frac}")
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let exp = n - 1;
        let exp_sign = if exp >= 0 { "+" } else { "-" };
        let (first, rest) = digits.split_at(1);
        if rest.is_empty() {
            format!("{first}e{exp_sign}{}", exp.abs())
        } else {
            format!("{first}.{rest}e{exp_sign}{}", exp.abs())
        }
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The integer guard names the offending pointer, and 2^53 itself is still
    /// representable (the boundary is inclusive).
    #[test]
    fn integers_beyond_two_to_the_53_have_no_canonical_form() {
        let at_bound = serde_json::json!({ "n": MAX_EXACT_INTEGER });
        assert_eq!(
            canonicalize(&at_bound).unwrap(),
            r#"{"n":9007199254740992}"#
        );
        let beyond = serde_json::json!({ "a": [ { "b/c": MAX_EXACT_INTEGER + 1 } ] });
        assert_eq!(
            canonicalize(&beyond),
            Err(CanonicalJsonError::IntegerOutOfRange {
                pointer: "/a/0/b~1c".to_string()
            })
        );
        let negative = serde_json::json!(-(MAX_EXACT_INTEGER as i64) - 1);
        assert!(canonicalize(&negative).is_err());
    }
}

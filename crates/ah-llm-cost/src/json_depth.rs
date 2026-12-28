// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading JSON that is nested past the parser's limit
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Nesting").
//!
//! `serde_json` refuses a whole document for one value nested too deeply in
//! it. A provider's response or a backlog file still holds token counts that
//! must not be lost with that value, so [`read_json`] reads the rest.

use serde::de::DeserializeOwned;

/// The most nested levels `serde_json` reads
/// (<https://docs.rs/serde_json/latest/serde_json/struct.Deserializer.html#method.disable_recursion_limit>).
pub const JSON_DEPTH_MAX: usize = 127;

/// Read `json`; an array or object nested deeper than [`JSON_DEPTH_MAX`]
/// levels is read as `null`.
///
/// # Errors
///
/// `json` is not JSON of a `T`, for another reason than its nesting.
pub fn read_json<T: DeserializeOwned>(json: &[u8]) -> serde_json::Result<T> {
    serde_json::from_slice(json).or_else(|error| match without_deep_values(json) {
        Some(shallower) => serde_json::from_slice(&shallower),
        None => Err(error),
    })
}

/// `json` with `null` in place of every array and object nested deeper than
/// [`JSON_DEPTH_MAX`] levels; `None` when it has none. It reads the text once
/// and does not recurse, so the nesting costs no stack.
fn without_deep_values(json: &[u8]) -> Option<Vec<u8>> {
    // Not one JSON document: an event stream, say.
    if !matches!(json.trim_ascii_start().first(), Some(b'{' | b'[')) {
        return None;
    }
    let mut kept = Vec::new();
    let (mut depth, mut deep) = (0_usize, false);
    let (mut in_string, mut escaped) = (false, false);
    for &byte in json {
        let mut closes = false;
        if in_string {
            in_string = escaped || byte != b'"';
            escaped = !escaped && byte == b'\\';
        } else {
            match byte {
                b'"' => in_string = true,
                b'{' | b'[' => {
                    depth += 1;
                    if depth == JSON_DEPTH_MAX + 1 {
                        kept.extend_from_slice(b"null");
                        deep = true;
                    }
                }
                b'}' | b']' => closes = true,
                _ => {}
            }
        }
        if depth <= JSON_DEPTH_MAX {
            kept.push(byte);
        }
        if closes {
            depth = depth.saturating_sub(1);
        }
    }
    deep.then_some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// `levels` arrays, one in the other.
    fn arrays(levels: usize) -> String {
        format!("{}{}", "[".repeat(levels), "]".repeat(levels))
    }

    #[test]
    fn only_what_is_nested_past_the_limit_is_read_as_null() {
        // The limit is the parser's.
        let within = arrays(JSON_DEPTH_MAX);
        assert!(serde_json::from_str::<Value>(&within).is_ok());
        assert!(serde_json::from_str::<Value>(&arrays(JSON_DEPTH_MAX + 1)).is_err());
        assert_eq!(without_deep_values(within.as_bytes()), None);

        // Brackets, quotes and escapes in texts are no nesting.
        let text = r#"]}[{ \" \\"#;
        let deep = format!(
            r#"{{"before":"{text}","deep":{},"after":[1,{{"b":"{text}"}}]}}"#,
            arrays(100_000).replacen("[]", &format!(r#"["{text}",{{"x":1}}]"#), 1)
        );
        let read: Value = read_json(deep.as_bytes()).expect("read");
        assert_eq!(read["before"], "]}[{ \" \\");
        assert_eq!(read["after"], json!([1, {"b": "]}[{ \" \\"}]));
        // The object around the arrays is one level.
        let expected = arrays(JSON_DEPTH_MAX - 1).replacen("[]", "[null]", 1);
        assert_eq!(read["deep"].to_string(), expected);
    }

    #[test]
    fn what_is_no_json_stays_an_error() {
        let open = "[".repeat(200);
        for text in ["", "{", "data: {}", open.as_str(), r#"{"a": nul}"#] {
            assert!(read_json::<Value>(text.as_bytes()).is_err(), "{text}");
        }
    }
}

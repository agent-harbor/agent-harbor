// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exact byte spans of JSON values addressed by RFC 6901 pointers.
//!
//! `serde_json::value::RawValue` borrows the exact source text of a value, so
//! walking a pointer through borrowed raw values yields a sub-slice of the
//! original document whose offset is the value's byte position. No copy of the
//! document is reformatted, so the span is exact for any whitespace or key
//! order the provider used.

use std::collections::HashMap;

use serde_json::value::RawValue;

/// Byte range `[start, end)` of the value at `pointer` inside `document`.
pub(crate) fn value_span(document: &str, pointer: &str) -> Option<(usize, usize)> {
    let mut raw: &str = serde_json::from_str::<&RawValue>(document).ok()?.get();
    if !pointer.is_empty() {
        let tokens = pointer.strip_prefix('/')?;
        for token in tokens.split('/') {
            let token = token.replace("~1", "/").replace("~0", "~");
            raw = match raw.as_bytes().first()? {
                b'{' => {
                    serde_json::from_str::<HashMap<String, &RawValue>>(raw).ok()?.get(&token)?.get()
                }
                b'[' => {
                    let index: usize = token.parse().ok()?;
                    serde_json::from_str::<Vec<&RawValue>>(raw).ok()?.get(index)?.get()
                }
                _ => return None,
            };
        }
    }
    let start = (raw.as_ptr() as usize).checked_sub(document.as_ptr() as usize)?;
    Some((start, start + raw.len()))
}

/// Exact source text of the value at `pointer` inside `document`.
pub(crate) fn value_text<'a>(document: &'a str, pointer: &str) -> Option<&'a str> {
    let (start, end) = value_span(document, pointer)?;
    document.get(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_span_returns_exact_source_bytes() {
        crate::test_log::run_logged("value_span_returns_exact_source_bytes", |_log| {
            let doc = "{\n  \"a\": [1, {\"b/c\": { \"x\" : \"y\" }}],\n  \"z\": null\n}";
            assert_eq!(value_text(doc, ""), Some(doc));
            assert_eq!(value_text(doc, "/a/1/b~1c"), Some("{ \"x\" : \"y\" }"));
            assert_eq!(value_text(doc, "/a/0"), Some("1"));
            assert_eq!(value_text(doc, "/z"), Some("null"));
            assert_eq!(value_text(doc, "/missing"), None);
            assert_eq!(value_text(doc, "/a/9"), None);
        });
    }
}

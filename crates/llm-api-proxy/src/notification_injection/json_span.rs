// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Byte spans of values inside a JSON document, so a response note can be
//! **inserted** into a provider's JSON body without re-serializing it.
//!
//! Re-serializing would reorder keys, re-escape strings and renormalize
//! numbers: every provider byte would be a proxy byte. Locating the one place
//! the note goes and splicing there keeps every provider byte as the provider
//! sent it, which is what lets the audit record describe the delivered body as
//! "the provider's bytes plus this insertion at this offset"
//! (`specs/Active-Proxy.md` § "Provider-original immutability").
//!
//! The scanner follows RFC 8259 (<https://www.rfc-editor.org/rfc/rfc8259>)
//! closely enough to skip any valid value. It is only ever run on a body that
//! `serde_json` has already parsed successfully, so it does not need to
//! diagnose malformed input; on anything unexpected it answers `None` and the
//! caller injects nothing.

use std::ops::Range;

/// One step of a path into a JSON document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathStep<'a> {
    /// A member of an object, by key.
    Key(&'a str),
    /// An element of an array, by position.
    Index(usize),
}

/// The byte range of the value at `path` in `document` (the whole value:
/// quotes of a string, brackets of an array or object), or `None` when the
/// path does not exist.
pub fn value_span(document: &[u8], path: &[PathStep<'_>]) -> Option<Range<usize>> {
    let mut scanner = Scanner {
        bytes: document,
        at: 0,
    };
    scanner.skip_whitespace();
    let mut start = scanner.at;
    for step in path {
        match (*step, scanner.peek()?) {
            (PathStep::Key(key), b'{') => {
                scanner.at += 1;
                start = scanner.find_member(key)?;
            }
            (PathStep::Index(index), b'[') => {
                scanner.at += 1;
                start = scanner.find_element(index)?;
            }
            _ => return None,
        }
    }
    scanner.at = start;
    scanner.skip_value()?;
    Some(start..scanner.at)
}

/// Whether the array or object spanning `span` in `document` has no members.
pub fn container_is_empty(document: &[u8], span: &Range<usize>) -> bool {
    let inner = &document[span.start + 1..span.end - 1];
    inner.iter().all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
}

struct Scanner<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        self.skip_whitespace();
        (self.peek()? == byte).then(|| self.at += 1)
    }

    /// Inside an object (just past `{`): the start of the value of the member
    /// named `key`, leaving the scanner there.
    ///
    /// An object naming `key` twice has no answer: RFC 8259 § 4 leaves the
    /// meaning of duplicate names to the parser, `serde_json` keeps the last
    /// and this scanner would find the first, so a splice there could land in
    /// a value the agent never reads.
    fn find_member(&mut self, key: &str) -> Option<usize> {
        self.skip_whitespace();
        if self.peek()? == b'}' {
            return None;
        }
        let mut found = None;
        loop {
            self.skip_whitespace();
            let key_start = self.at;
            self.skip_string()?;
            let raw_key = &self.bytes[key_start..self.at];
            self.expect(b':')?;
            self.skip_whitespace();
            let value_start = self.at;
            if decoded_key_equals(raw_key, key) {
                if found.is_some() {
                    return None;
                }
                found = Some(value_start);
            }
            self.skip_value()?;
            self.skip_whitespace();
            match self.peek()? {
                b',' => self.at += 1,
                b'}' => {
                    let start = found?;
                    self.at = start;
                    return Some(start);
                }
                _ => return None,
            }
        }
    }

    /// Inside an array (just past `[`): the start of element `index`.
    fn find_element(&mut self, index: usize) -> Option<usize> {
        self.skip_whitespace();
        if self.peek()? == b']' {
            return None;
        }
        let mut position = 0;
        loop {
            self.skip_whitespace();
            if position == index {
                return Some(self.at);
            }
            self.skip_value()?;
            self.skip_whitespace();
            match self.peek()? {
                b',' => self.at += 1,
                _ => return None,
            }
            position += 1;
        }
    }

    /// Skip one value starting at the scanner (after whitespace).
    fn skip_value(&mut self) -> Option<()> {
        self.skip_whitespace();
        match self.peek()? {
            b'"' => self.skip_string(),
            b'{' | b'[' => self.skip_container(),
            b't' => self.skip_literal(b"true"),
            b'f' => self.skip_literal(b"false"),
            b'n' => self.skip_literal(b"null"),
            b'-' | b'0'..=b'9' => {
                while matches!(
                    self.peek(),
                    Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                ) {
                    self.at += 1;
                }
                Some(())
            }
            _ => None,
        }
    }

    fn skip_literal(&mut self, literal: &[u8]) -> Option<()> {
        let end = self.at.checked_add(literal.len())?;
        (self.bytes.get(self.at..end)? == literal).then(|| self.at = end)
    }

    /// Skip a string, quotes included.
    fn skip_string(&mut self) -> Option<()> {
        if self.peek()? != b'"' {
            return None;
        }
        self.at += 1;
        loop {
            match self.peek()? {
                b'"' => {
                    self.at += 1;
                    return Some(());
                }
                b'\\' => self.at += 2,
                _ => self.at += 1,
            }
        }
    }

    /// Skip an array or object, brackets included, honouring strings.
    fn skip_container(&mut self) -> Option<()> {
        let mut depth = 0usize;
        loop {
            match self.peek()? {
                b'"' => {
                    self.skip_string()?;
                    continue;
                }
                b'{' | b'[' => depth += 1,
                b'}' | b']' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        self.at += 1;
                        return Some(());
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
    }
}

/// Whether a raw JSON string token (quotes included) decodes to `key`.
fn decoded_key_equals(raw: &[u8], key: &str) -> bool {
    let inner = &raw[1..raw.len() - 1];
    if !inner.contains(&b'\\') {
        return inner == key.as_bytes();
    }
    serde_json::from_slice::<String>(raw).is_ok_and(|decoded| decoded == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_follow_the_path_through_nested_values() {
        let document = br#" {"a": "x\"]}", "choices": [ {"n": 1}, {"message": {"content": "hi \\ there", "x": null}} ], "content": [] } "#;
        let content = value_span(document, &[PathStep::Key("content")]).expect("top-level content");
        assert_eq!(&document[content.clone()], b"[]");
        assert!(container_is_empty(document, &content));
        let nested = value_span(
            document,
            &[
                PathStep::Key("choices"),
                PathStep::Index(1),
                PathStep::Key("message"),
                PathStep::Key("content"),
            ],
        )
        .expect("nested content");
        assert_eq!(&document[nested], br#""hi \\ there""#);
        let null = value_span(
            document,
            &[
                PathStep::Key("choices"),
                PathStep::Index(1),
                PathStep::Key("message"),
                PathStep::Key("x"),
            ],
        )
        .expect("null member");
        assert_eq!(&document[null], b"null");
        assert!(value_span(document, &[PathStep::Key("missing")]).is_none());
        assert!(value_span(document, &[PathStep::Key("choices"), PathStep::Index(2)]).is_none());
        assert!(value_span(document, &[PathStep::Key("a"), PathStep::Index(0)]).is_none());
    }

    #[test]
    fn an_escaped_key_is_compared_decoded() {
        let document = br#"{"x": 1, "con\u0074ent": [1, 2]}"#;
        let span = value_span(document, &[PathStep::Key("content")]).expect("found");
        assert_eq!(&document[span.clone()], b"[1, 2]");
        assert!(!container_is_empty(document, &span));
    }

    #[test]
    fn a_duplicated_key_has_no_span() {
        let document = br#"{"content": "first", "id": 1, "content": null}"#;
        assert_eq!(value_span(document, &[PathStep::Key("content")]), None);
        assert!(value_span(document, &[PathStep::Key("id")]).is_some());
    }
}

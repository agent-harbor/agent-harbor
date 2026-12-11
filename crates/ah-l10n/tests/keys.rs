// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keys against the shared vectors (specs/Localization.md § Message API,
//! Keys). The vectors are written by the independent Python reference
//! `l10n/tools/l10n_vectors.py`, never by this crate.

use ah_l10n::key;

fn vectors() -> toml::Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../l10n/key-vectors.toml");
    let text = std::fs::read_to_string(path).expect("l10n/key-vectors.toml is readable");
    toml::from_str(&text).expect("key vectors parse")
}

fn table<'a>(v: &'a toml::Value, name: &str) -> &'a [toml::Value] {
    v.get(name).and_then(|t| t.as_array()).map(Vec::as_slice).unwrap_or(&[])
}

fn s<'a>(v: &'a toml::Value, field: &str) -> &'a str {
    v.get(field)
        .and_then(|f| f.as_str())
        .unwrap_or_else(|| panic!("vector lacks {field}: {v:?}"))
}

fn hex(v: &toml::Value) -> u64 {
    u64::from_str_radix(s(v, "key"), 16).expect("hex key")
}

fn ctx(v: &toml::Value) -> Option<&str> {
    Some(s(v, "ctx")).filter(|c| !c.is_empty())
}

#[test]
fn ah_l10n_key_vectors() {
    let v = vectors();
    let mut compared = 0;
    for vector in table(&v, "literal") {
        let k = key::literal_key(ctx(vector), s(vector, "text"));
        assert_eq!(k, hex(vector), "literal {vector:?}");
        assert_eq!(
            key::spell(k),
            s(vector, "spelling"),
            "spelling of {vector:?}"
        );
        compared += 1;
    }
    for vector in table(&v, "id") {
        let k = key::id_key(s(vector, "id"));
        assert_eq!(k, hex(vector), "id {vector:?}");
        assert_eq!(key::spell(k), s(vector, "spelling"));
        compared += 1;
    }
    for vector in table(&v, "plural") {
        let k = key::plural_key(
            ctx(vector),
            s(vector, "count"),
            s(vector, "singular"),
            s(vector, "plural"),
        );
        assert_eq!(k, hex(vector), "plural {vector:?}");
        assert_eq!(key::spell(k), s(vector, "spelling"));
        compared += 1;
    }
    for vector in table(&v, "spelling") {
        assert_eq!(key::spell(hex(vector)), s(vector, "spelling"));
        assert_eq!(
            key::parse_spelling(s(vector, "spelling")),
            Some(hex(vector))
        );
        compared += 1;
    }
    // Vacuity guard: every vector in the file was compared.
    let total: usize =
        ["literal", "id", "plural", "spelling"].iter().map(|t| table(&v, t).len()).sum();
    assert_eq!(compared, total);
    assert!(
        total >= 30,
        "the vector file is suspiciously small: {total}"
    );
}

#[test]
fn ah_l10n_key_normalization_and_domains() {
    // NFC and CR LF are normalized in the text, never in the context.
    assert_eq!(
        key::literal_key(None, "Cafe\u{301}"),
        key::literal_key(None, "Caf\u{e9}")
    );
    assert_eq!(
        key::literal_key(None, "a\r\nb"),
        key::literal_key(None, "a\nb")
    );
    assert_ne!(
        key::literal_key(Some("Cafe\u{301}"), "x"),
        key::literal_key(Some("Caf\u{e9}"), "x")
    );
    // Domains keep a literal apart from a typed ID with the same text.
    assert_ne!(
        key::literal_key(None, "topic-replies"),
        key::id_key("topic-replies")
    );
    // Whitespace is part of the text.
    assert_ne!(
        key::literal_key(None, "Save "),
        key::literal_key(None, "Save")
    );
    assert_eq!(
        key::parse_spelling("t-g000000000000"),
        None,
        "top digit beyond f overflows 64 bits"
    );
    assert_eq!(
        key::parse_spelling("t-000000000000i"),
        None,
        "i is not in the alphabet"
    );
}

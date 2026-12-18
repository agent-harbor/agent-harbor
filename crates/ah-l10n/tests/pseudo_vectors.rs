// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The pseudo-locale transforms against `l10n/pseudo-vectors.toml`
//! (specs/Localization.md § Pseudo-locales), written by the independent
//! reference `l10n/tools/l10n_vectors.py`.

use ah_l10n::shared::literal;
use ah_l10n::{Catalogs, Direction, LocaleEnv, Localizer, Msg};

fn vectors() -> toml::Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../l10n/pseudo-vectors.toml"
    );
    toml::from_str(&std::fs::read_to_string(path).expect("pseudo vectors readable")).expect("parse")
}

/// A message for arbitrary source text, as `t!` would build it.
fn message(source: &str, args: &toml::value::Table) -> Msg {
    let pieces = literal::scan(source).expect("vector source scans");
    let entry: &'static str =
        Box::leak(literal::literal_entry("t-vector", &pieces).into_boxed_str());
    let bound = args
        .iter()
        .map(|(name, value)| {
            let name: &'static str = Box::leak(name.clone().into_boxed_str());
            (
                name,
                ah_l10n::Arg::Text(value.as_str().expect("string arg").to_string()),
            )
        })
        .collect();
    ah_l10n::__private::literal_msg("vectors", "t-vector", entry, 0, bound)
}

static NONE: Catalogs = Catalogs::EMPTY;

// Tests are debug builds, which offer the pseudo-locales.
const _: () = assert!(
    ah_l10n::PSEUDO_OFFERED,
    "tests run with pseudo-locales offered"
);

fn localizer(tag: &str) -> Localizer {
    Localizer::builder(&NONE)
        .configured(Some(tag))
        .env(LocaleEnv::default())
        .build()
}

#[test]
fn ah_l10n_pseudo_vectors() {
    let v = vectors();
    let accents = v.get("accents").and_then(|a| a.as_table()).expect("accents table");
    assert_eq!(accents.len(), 52);
    for (plain, accented) in accents {
        let plain = plain.chars().next().expect("one char");
        assert_eq!(
            ah_l10n::pseudo::accent(plain).to_string(),
            accented.as_str().unwrap(),
            "accent of {plain}"
        );
    }
    assert_eq!(
        v.get("filler").and_then(|f| f.as_str()),
        Some(ah_l10n::pseudo::FILLER)
    );

    let en_xa = localizer("en-XA");
    let ar_xb = localizer("ar-XB");
    assert_eq!(en_xa.direction(), Direction::LeftToRight);
    assert_eq!(ar_xb.direction(), Direction::RightToLeft);
    let list = v.get("vector").and_then(|l| l.as_array()).expect("vectors");
    assert!(list.len() >= 5);
    for vector in list {
        let source = vector.get("source").and_then(|s| s.as_str()).unwrap();
        let empty = toml::value::Table::new();
        let args = vector.get("args").and_then(|a| a.as_table()).unwrap_or(&empty);
        let msg = message(source, args);
        assert_eq!(
            en_xa.format(&msg),
            vector.get("en-XA").and_then(|s| s.as_str()).unwrap(),
            "en-XA of {source:?}"
        );
        assert_eq!(
            ar_xb.format(&msg),
            vector.get("ar-XB").and_then(|s| s.as_str()).unwrap(),
            "ar-XB of {source:?}"
        );
    }
}

#[test]
fn ah_l10n_literal_encoding_round_trips() {
    // Text Fluent would otherwise trim, drop or read as syntax renders as written.
    let english = localizer("en");
    for text in [
        "Save draft",
        "  leading blanks",
        "trailing blanks  ",
        "[not a variant",
        "*not a default",
        ".not an attribute",
        "line one\nline two",
        "line one\n\n\nafter blank lines",
        "\nstarts with a newline",
        "ends with a newline\n",
        "tab\tinside",
        "quote \" and backslash \\",
        "brace {\"{\"} literal",
    ] {
        let msg = message(text, &toml::value::Table::new());
        let expected = text.replace("{\"{\"}", "{");
        assert_eq!(english.format(&msg), expected, "round trip of {text:?}");
    }
    for bad in [
        "a { b",
        "a } b",
        "{$1x}",
        "{$}",
        "{ $spaced }",
        "{\"unclosed",
    ] {
        assert!(literal::scan(bad).is_err(), "{bad:?} must not scan");
    }
}

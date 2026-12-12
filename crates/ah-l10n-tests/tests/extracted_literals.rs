// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The committed `l10n/en/fixture.literals.ftl` is what the extractor writes
//! from this crate's sources (specs/Localization.md § Message API,
//! "Extraction"; catalog checker rule 6), and the extractor sees every call.

use std::path::Path;

#[test]
fn ah_l10n_extracted_literals_are_current() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let report = ah_l10n::extract::extract_crate(crate_dir, true).expect("extraction succeeds");
    assert!(
        !report.changed,
        "{} is stale: run `just l10n-extract`",
        report.literals_file.display()
    );
    let scanned = ah_l10n::extract::scan_crate(crate_dir).expect("scan");
    assert_eq!(scanned.namespace, "fixture");
    // Vacuity guard: the six literals of src/lib.rs, with context and locations.
    assert_eq!(
        scanned.literals.len(),
        6,
        "{:?}",
        scanned.literals.keys().collect::<Vec<_>>()
    );
    let open = &scanned.literals["t-36zbbz93zg5k5"];
    assert_eq!(open.described.ctx.as_deref(), Some("verb"));
    assert!(open.locations.iter().all(|l| l.starts_with("src/lib.rs:")));
}

/// A crate with no literals and no literals file is current (`just
/// l10n-check` over ah-tui before its text is extracted), and extraction writes
/// no empty file for it.
#[test]
fn ah_l10n_extractor_needs_no_file_without_literals() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"x\"\n[package.metadata.ah-l10n]\nnamespace = \"x\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
    let report = ah_l10n::extract::extract_crate(root, true).unwrap();
    assert!(!report.changed, "no literals and no file is current");
    ah_l10n::extract::extract_crate(root, false).unwrap();
    assert!(
        !report.literals_file.exists(),
        "no empty literals file is written"
    );
    // Vacuity guard: with a literal, the missing file is stale.
    std::fs::write(root.join("src/lib.rs"), "fn a() { t!(\"Hi\"); }\n").unwrap();
    assert!(ah_l10n::extract::extract_crate(root, true).unwrap().changed);
}

#[test]
fn ah_l10n_extractor_rejects_collisions_and_carries_rewordings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("l10n/en")).unwrap();
    std::fs::create_dir_all(root.join("l10n/de")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"x\"\n[package.metadata.ah-l10n]\nnamespace = \"x\"\n",
    )
    .unwrap();

    // Two texts with one explicit id collide.
    std::fs::write(
        root.join("src/lib.rs"),
        "fn a() { t!(\"One\", id = \"x-k\"); t!(\"Two\", id = \"x-k\"); }\n",
    )
    .unwrap();
    let error = ah_l10n::extract::scan_crate(root).err().expect("collision is an error");
    assert!(error.contains("key collision"), "{error}");

    // A rewording keeps its translation, marked fuzzy, under the new key.
    std::fs::write(
        root.join("src/lib.rs"),
        "fn a() {\n    t!(\"Save draft\");\n}\n",
    )
    .unwrap();
    ah_l10n::extract::extract_crate(root, false).unwrap();
    let old_key = ah_l10n::key::spell(ah_l10n::key::literal_key(None, "Save draft"));
    std::fs::write(
        root.join("l10n/de/x.literals.ftl"),
        format!("{old_key} = Entwurf speichern\n"),
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "fn a() {\n    t!(\"Save the draft\");\n}\n",
    )
    .unwrap();
    let report = ah_l10n::extract::extract_crate(root, false).unwrap();
    assert_eq!(report.carried.len(), 1);
    let new_key = ah_l10n::key::spell(ah_l10n::key::literal_key(None, "Save the draft"));
    let carried = std::fs::read_to_string(root.join("l10n/de/x.literals.ftl")).unwrap();
    assert_eq!(
        carried,
        format!("# fuzzy: was {old_key}\n{new_key} = Entwurf speichern\n")
    );
}

/// A temporary crate `x` whose `src/lib.rs` is `source`.
fn temp_crate(source: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\n[package.metadata.ah-l10n]\nnamespace = \"x\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), source).unwrap();
    dir
}

/// t!/tn! written inside other macros' arguments reach the catalog: the TUI's
/// shapes `format!(" {} ", tr(&t!("…")))` and `vec![Span::raw(tr(&t!("…")))]`,
/// a plural inside format!, and two macros deep (fleet-review-2,
/// review-l10n-tui-bc finding 1: 74 TUI call sites were left out).
#[test]
fn ah_l10n_extractor_finds_calls_inside_other_macros() {
    let dir = temp_crate(
        r#"fn a(count: u64) {
    let title = format!(" {} ", tr(&t!("Agent activity")));
    let spans = vec![Span::raw(tr(&t!("Press enter")))];
    let files = format!("[{}]", tr(&tn!("{$count} file", "{$count} files", count = count)));
    let deep = vec![format!("{}", tr(&t!("Two macros deep", ctx = "test")))];
    let direct = t!("Direct");
    // t!("In a comment") and "t!(\"In a string\")" are not calls.
    let not_a_call = "t!(\"In a string\")";
}
"#,
    );
    let scanned = ah_l10n::extract::scan_crate(dir.path()).unwrap();
    let mut texts: Vec<String> =
        scanned.literals.values().map(|l| l.described.entry.clone()).collect();
    texts.sort();
    let joined = texts.join("\n");
    for expected in [
        "Agent activity",
        "Press enter",
        "file",
        "Two macros deep",
        "Direct",
    ] {
        assert!(
            joined.contains(expected),
            "{expected} was not extracted:\n{joined}"
        );
    }
    assert!(
        !joined.contains("In a comment") && !joined.contains("In a string"),
        "{joined}"
    );
    // Vacuity guard: exactly the five calls, the plural among them.
    assert_eq!(scanned.literals.len(), 5, "{joined}");
    let deep = scanned
        .literals
        .values()
        .find(|l| l.described.entry.contains("Two macros deep"))
        .unwrap();
    assert_eq!(deep.described.ctx.as_deref(), Some("test"));
    assert_eq!(
        deep.locations.iter().next().map(String::as_str),
        Some("src/lib.rs:5")
    );
}

/// A call the extractor cannot reach is an error, so `just l10n-extract
/// --check` fails instead of passing with a message missing from the catalog.
#[test]
fn ah_l10n_extractor_fails_on_a_call_it_cannot_reach() {
    // cfg_attr's arguments are tokens no visitor or macro walk descends into.
    let dir = temp_crate(
        "#[cfg_attr(any(), doc = t!(\"Hidden\"))]\nfn a() {}\nfn b() { let _ = t!(\"Seen\"); }\n",
    );
    let error = ah_l10n::extract::scan_crate(dir.path())
        .err()
        .expect("a missed call is an error");
    assert!(
        error.contains("src/lib.rs:1") && error.contains("cannot reach"),
        "{error}"
    );
    let error = ah_l10n::extract::extract_crate(dir.path(), true).err().expect("--check fails");
    assert!(error.contains("cannot reach"), "{error}");
    // Negative control: without the unreachable call the crate extracts.
    let ok = temp_crate("fn b() { let _ = t!(\"Seen\"); }\n");
    assert!(ah_l10n::extract::scan_crate(ok.path()).is_ok());
}

/// The scanner's edges (fleet-review-2, review-l10n-ah-extract-nested Lows):
/// a `::` path inside a macro, a raw-string message, a call inside another
/// call's arguments; and no call counted in a raw string, a doc or block
/// comment, or in `t != x`.
#[test]
fn ah_l10n_extractor_edges() {
    let dir = temp_crate(
        r##"/// t!("In a doc comment") is not a call.
fn a(t: u32, tn: u32, x: u32) {
    /* t!("In a block comment") */
    let qualified = format!("{}", tr(&ah_l10n::t!("Qualified")));
    let raw = vec![tr(&t!(r"Raw text"))];
    // Nested inside a call that is itself inside format!: only the token walk sees it.
    let nested = format!("{}", tr(&t!("Hello, {$name}!", name = tr(&t!("World")))));
    let not_a_call = r#"t!("In a raw string")"#;
    if t != x && tn != 3 {}
}
"##,
    );
    let scanned = ah_l10n::extract::scan_crate(dir.path()).unwrap();
    let mut texts: Vec<String> =
        scanned.literals.values().map(|l| l.described.entry.clone()).collect();
    texts.sort();
    let joined = texts.join("\n");
    for expected in ["Qualified", "Raw text", "Hello, ", "World"] {
        assert!(
            joined.contains(expected),
            "{expected} was not extracted:\n{joined}"
        );
    }
    for absent in ["doc comment", "block comment", "raw string"] {
        assert!(!joined.contains(absent), "{absent} was counted:\n{joined}");
    }
    assert_eq!(scanned.literals.len(), 4, "{joined}");
}

/// A literal call in a `macro_rules!` body is an error (its expansions are not
/// extracted); a templated call there is not a message and is skipped.
#[test]
fn ah_l10n_extractor_rejects_literal_calls_in_macro_rules() {
    let dir = temp_crate(
        "macro_rules! label {\n    () => { t!(\"In a template\") };\n    ($e:literal) => { t!($e) };\n}\nfn b() { let _ = t!(\"Seen\"); }\n",
    );
    let error = ah_l10n::extract::scan_crate(dir.path())
        .err()
        .expect("a literal call in a template is an error");
    assert!(
        error.contains("src/lib.rs:2") && error.contains("macro_rules!"),
        "{error}"
    );
    assert!(
        !error.contains("src/lib.rs:3"),
        "the templated call is not reported: {error}"
    );
    // Negative control: the templated arm alone extracts.
    let ok = temp_crate(
        "macro_rules! label {\n    ($e:literal) => { t!($e) };\n}\nfn b() { let _ = t!(\"Seen\"); }\n",
    );
    assert!(ah_l10n::extract::scan_crate(ok.path()).is_ok());
}

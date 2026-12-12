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

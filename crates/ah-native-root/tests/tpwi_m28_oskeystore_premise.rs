// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]
// the measured verdict is printed, as the
// sibling TPWI tests in this crate do (tpwi_m24_measured_launch.rs:6,
// tpwi_m24_pin_installer.rs:6): `eprintln!` is banned workspace-wide by
// clippy.toml, and a test whose figures are only asserted and never shown
// makes the next reader re-derive them.

//! TPWI **M28** — gating a PREMISE the campaign publishes about this crate.
//!
//! # What this pins, and why a doc comment was not enough
//!
//! M23 residual 5 requires that `StoreProvenance::OsKeystore` report
//! `deployment_rewritable: false` only where that holds. The campaign's answer
//! is that the clause is a requirement on **an arm no shipped code reaches**:
//! every construction of that variant is inside `policy.rs`'s own
//! `#[cfg(test)]` module, so there is no production value for the clause to be
//! true or false of.
//!
//! That is a statement about the tree, and it was recorded in prose — in this
//! campaign's ledger and in `ah-vault`'s own
//! `tpwi_m23_tpm_pcr_binding.rs` module header — with **nothing failing when it
//! stops being true**. A published absence with a one-way tripwire is the shape
//! M26 unit 7 named: the marker stays green while the fact underneath it
//! changes. The moment someone adds a production constructor, M23 residual 5
//! becomes answerable and the ledger's reason for leaving it open becomes
//! false, and the person who should hear about it first is whoever added the
//! constructor.
//!
//! So this asserts the premise rather than describing it.

use std::path::{Path, PathBuf};

/// This crate's `src/`.
fn crate_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Is `line` a comment line?
///
/// The needle below names a Rust path that also appears in prose — including in
/// this file's own header — so a comment naming the thing must not count as the
/// thing. That is the mention-versus-construction distinction this campaign
/// records in seven forms.
fn is_comment_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*')
}

/// Constructions of `needle` in `text`, split by whether they precede the
/// file's first `#[cfg(test)]`.
///
/// Brace depth is not needed here: the split is positional, and the boundary is
/// the one marker the campaign's other scanners use. `None` for the marker means
/// the whole file is production, which is the fail-closed reading.
fn split_at_cfg_test(text: &str, needle: &str) -> (Vec<usize>, Vec<usize>) {
    let cut = text.find("#[cfg(test)]").unwrap_or(text.len());
    let mut production = Vec::new();
    let mut test_side = Vec::new();
    let mut offset = 0usize;
    for (index, line) in text.lines().enumerate() {
        if !is_comment_line(line) && line.contains(needle) {
            if offset < cut {
                production.push(index + 1);
            } else {
                test_side.push(index + 1);
            }
        }
        offset += line.len() + 1;
    }
    (production, test_side)
}

/// `StoreProvenance::OsKeystore` has no production constructor, and the scanner
/// that says so is calibrated (M23 residual 5's premise).
#[test]
fn t_the_oskeystore_arm_has_no_production_constructor() {
    let policy =
        std::fs::read_to_string(crate_src().join("policy.rs")).expect("read src/policy.rs");

    // THE NEEDLE IS A CONSTRUCTION, not the name. The brace excludes match
    // patterns (`StoreProvenance::OsKeystore { .. } =>`) — which is why the
    // count below is of constructions and not of mentions... except that a
    // pattern also carries a brace, so the positive control measures what the
    // needle really catches rather than what its author hoped.
    const CTOR: &str = "StoreProvenance::OsKeystore {";
    let (production, test_side) = split_at_cfg_test(&policy, CTOR);

    // THE POSITIVE CONTROL, first: the scanner must be able to see this variant
    // at all. If the test-side count were zero the assertion below would be a
    // fact about a broken scanner rather than about the tree.
    assert!(
        !test_side.is_empty(),
        "the scanner found NO `{CTOR}` anywhere in policy.rs, so it cannot see this variant and \
         the production assertion below would prove nothing. Either the variant was renamed (in \
         which case fix this needle) or the scanner is broken."
    );

    // THE KNOWN-ABSENT NEGATIVE: a needle shaped like the real one but naming
    // nothing, so the scanner is shown to discriminate rather than to match
    // anything brace-shaped.
    let (absent_production, absent_test) =
        split_at_cfg_test(&policy, "StoreProvenance::OsKeystoreAbsentVariant {");
    assert!(
        absent_production.is_empty() && absent_test.is_empty(),
        "the scanner matched a variant that is not in the tree, so its hits are not evidence"
    );

    // THE PREMISE.
    assert!(
        production.is_empty(),
        "`{CTOR}` now has {} PRODUCTION construction(s), at line(s) {production:?}.\n\
         \n\
         M23 residual 5 is recorded as open BECAUSE this arm was unreachable from shipped code: \
         the clause asks that `OsKeystore` report `deployment_rewritable: false` only where that \
         holds, and with no production value there was nothing for it to hold of. That reason is \
         now false.\n\
         \n\
         So either close M23 residual 5 against this new constructor -- which also needs a \
         platform whose keystore can bind an item to a code identity, since the clause requires \
         asserting from the KEYSTORE's own error rather than the caller's -- or record why the \
         new construction does not make the clause answerable. Do not simply raise the number \
         here: the number is the campaign's reason for leaving a security clause open.",
        production.len()
    );

    eprintln!(
        "TPWI-M28 MEASURED {CTOR}: production=0 test_side={} at line(s) {test_side:?}; \
         scanner calibrated with a positive control and a known-absent negative",
        test_side.len()
    );
}

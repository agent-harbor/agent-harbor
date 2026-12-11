// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `name[@version]` Extension references and the effective Extension set
//! (`ah_extensions::resolver`; `specs/Extensions.md`).
//!
//! - An `ExtensionRef` displays as the `name[@version]` text it stands for,
//!   so a displayed reference parses back to the same reference.
//! - An `EffectiveExtensionSet` reports how many distinct Extensions it
//!   holds, and whether it holds none.
//!
//! The real manifest parser and validator (`Extension::from_str`) parse the
//! Extensions; nothing is mocked.

mod support;

use std::io::Write;

use ah_extensions::{Extension, ExtensionRef, resolve};
use support::logged;

/// A minimal, valid Extension named `name` (a manifest only, no payload).
fn plain(name: &str) -> Extension {
    Extension::from_str(&format!(
        "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"The {name} fixture.\"\n"
    ))
    .unwrap_or_else(|error| panic!("the {name} fixture manifest parses: {error}"))
}

/// A pinned reference displays as `name@version`, and an unpinned one as its
/// bare name. A displayed reference parses back to the same reference. A
/// reference parsed from text with surrounding blanks displays without them.
///
/// Kills `crates/ah-extensions/src/resolver.rs:65:9: replace <impl
/// std::fmt::Display for ExtensionRef>::fmt -> std::fmt::Result with
/// Ok(Default::default())`. Under that mutant every reference displays as the
/// empty text.
#[test]
fn an_extension_reference_displays_as_name_at_version_and_parses_back() {
    logged("extension-ref-display", |log| {
        let pinned = ExtensionRef::new("repo-stats", Some("1.2.0".to_string()));
        let bare = ExtensionRef::new("figma-wireframing", None);
        writeln!(log, "pinned: {pinned}; bare: {bare}")?;
        assert_eq!(
            pinned.to_string(),
            "repo-stats@1.2.0",
            "a pinned reference displays as `name@version`"
        );
        assert_eq!(
            bare.to_string(),
            "figma-wireframing",
            "an unpinned reference displays as its bare name"
        );

        for reference in [pinned, bare] {
            let displayed = reference.to_string();
            let reparsed = displayed.parse::<ExtensionRef>().map_err(|error| {
                format!("the displayed reference '{displayed}' parses: {error}")
            })?;
            assert_eq!(
                reparsed, reference,
                "a displayed reference parses back to the same reference"
            );
        }

        let padded: ExtensionRef = " repo-stats @ 1.2.0 ".parse().map_err(|error| {
            format!("a pinned reference with surrounding blanks parses: {error}")
        })?;
        writeln!(log, "padded: {padded}")?;
        assert_eq!(
            padded.to_string(),
            "repo-stats@1.2.0",
            "a parsed reference displays in its canonical form, without the blanks"
        );
        Ok(())
    });
}

/// The effective set counts each distinct Extension once. An empty selection
/// resolves to an empty set (length 0, empty). Two distinct Extensions, one
/// of them listed twice, resolve to a set of two that is not empty.
///
/// Kills two mutants:
/// - `crates/ah-extensions/src/resolver.rs:82:9: replace
///   EffectiveExtensionSet::len -> usize with 1`. The empty set would report
///   one Extension.
/// - `crates/ah-extensions/src/resolver.rs:87:9: replace
///   EffectiveExtensionSet::is_empty -> bool with true`. The set of two would
///   report itself empty.
#[test]
fn an_effective_set_reports_how_many_distinct_extensions_it_holds() {
    logged("effective-set-size", |log| {
        let empty = resolve(Vec::<Extension>::new())?;
        writeln!(
            log,
            "empty selection: len = {}, is_empty = {}",
            empty.len(),
            empty.is_empty()
        )?;
        assert_eq!(
            empty.len(),
            0,
            "an empty selection resolves to an effective set of no Extensions"
        );
        assert!(
            empty.is_empty(),
            "an effective set holding no Extension is empty"
        );

        let alpha = plain("alpha");
        let set = resolve(vec![alpha.clone(), plain("beta"), alpha])?;
        let names = set.extras.iter().map(Extension::name).collect::<Vec<_>>();
        writeln!(
            log,
            "[alpha, beta, alpha]: {names:?}, len = {}, is_empty = {}",
            set.len(),
            set.is_empty()
        )?;
        assert_eq!(
            names,
            ["alpha", "beta"],
            "the repeated Extension is collapsed to its first occurrence"
        );
        assert_eq!(
            set.len(),
            2,
            "the effective set counts each distinct Extension once"
        );
        assert!(
            !set.is_empty(),
            "an effective set holding Extensions is not empty"
        );
        Ok(())
    });
}

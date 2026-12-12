// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider layering (specs/Localization.md § Catalog providers; L10N.T5
//! ah_l10n_provider_layering): overrides beat files beat the compiled
//! catalog beat English, and entries that fail the load-time checks are
//! refused with their reasons. Needs the `static`, `files` and `overrides`
//! features (this crate's defaults); the builds without them are in
//! build_matrix.rs.

use ah_l10n::{LocaleEnv, Localizer};
use ah_l10n_tests::{CATALOGS, msg};

const OVERRIDE: &str = "Überschrieben (override)";
const FILE: &str = "Aus der Datei (files)";
const COMPILED: &str = "Kompiliert (de)";
const ENGLISH: &str = "Layered English";

fn files_dir(entries: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(dir.path().join("de")).unwrap();
    std::fs::write(dir.path().join("de/fixture.ftl"), entries).unwrap();
    dir
}

fn base() -> ah_l10n::LocalizerBuilder {
    Localizer::builder(&CATALOGS).configured(Some("de")).env(LocaleEnv::default())
}

#[test]
fn ah_l10n_provider_layering() {
    // Vacuity guard: the four texts are distinct.
    let texts = [OVERRIDE, FILE, COMPILED, ENGLISH];
    for (i, a) in texts.iter().enumerate() {
        for b in &texts[i + 1..] {
            assert_ne!(a, b);
        }
    }
    let layered = msg::fixture::layered();
    let dir = files_dir(&format!("fixture-layered = {FILE}\n"));

    let all = base()
        .files_dir(Some(dir.path().to_path_buf()))
        .override_source("de", "fixture", &format!("fixture-layered = {OVERRIDE}\n"))
        .build();
    assert_eq!(all.format(&layered), OVERRIDE);

    let files_and_static = base().files_dir(Some(dir.path().to_path_buf())).build();
    assert_eq!(files_and_static.format(&layered), FILE);

    let compiled = base().build();
    assert_eq!(compiled.format(&layered), COMPILED);

    let english = Localizer::builder(&CATALOGS).configured(Some("fr")).build();
    assert_eq!(english.format(&layered), ENGLISH);
    for localizer in [&all, &files_and_static, &compiled, &english] {
        assert!(
            localizer.refusals().is_empty(),
            "{:?}",
            localizer.refusals()
        );
    }
}

#[test]
fn ah_l10n_load_time_refusals() {
    let dir = files_dir(
        "fixture-layered = { $unknown } kaputt\n\
         fixture-greeting = { $user ->\n    [one] Eins\n   *[other] Viele\n}\n\
         # fuzzy: was fixture-old\n\
         fixture-save-status-saved = Unbestätigt\n\
         fixture-not-in-english = Wer bin ich\n\
         fixture-save = Speichern\n    .placeholder = Neu\n\
         fixture-only-english = Gut aus der Datei\n",
    );
    let localizer = base().files_dir(Some(dir.path().to_path_buf())).build();
    let reasons: Vec<(String, String)> = localizer
        .refusals()
        .iter()
        .map(|r| (r.id.clone().unwrap_or_default(), r.reason.clone()))
        .collect();
    let reason = |id: &str| {
        reasons
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, r)| r.clone())
            .unwrap_or_else(|| panic!("{id} not refused: {reasons:?}"))
    };
    assert!(reason("fixture-layered").contains("$unknown"));
    assert!(reason("fixture-greeting").contains("as a number"));
    assert!(reason("fixture-save-status-saved").starts_with("fuzzy"));
    assert!(reason("fixture-not-in-english").contains("no English message"));
    assert!(reason("fixture-save").contains(".placeholder"));
    assert_eq!(reasons.len(), 5, "{reasons:?}");
    // Refused entries leave the previous layer's text; accepted ones apply.
    assert_eq!(localizer.format(&msg::fixture::layered()), COMPILED);
    assert_eq!(
        localizer.format(&msg::fixture::save_status_saved()),
        "Gespeichert"
    );
    assert_eq!(
        localizer.format(&msg::fixture::only_english()),
        "Gut aus der Datei"
    );
}

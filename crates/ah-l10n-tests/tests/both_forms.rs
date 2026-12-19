// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Both message forms in English and in translated fixture locales
//! (specs/Localization.md L10N-AREQ2, § Message API; milestone L10N.T5).

use ah_l10n::{Direction, LocaleEnv, Localizer, key};
use ah_l10n_tests::{CATALOGS, files, msg, online, only_english, open_verb, replied, save_draft};

fn localizer(tag: &str) -> Localizer {
    let localizer = Localizer::builder(&CATALOGS)
        .configured(Some(tag))
        .env(LocaleEnv::default())
        .build();
    assert!(
        localizer.refusals().is_empty(),
        "no refusals: {:?}",
        localizer.refusals()
    );
    localizer
}

#[test]
fn ah_l10n_both_forms() {
    let en = localizer("en");
    let de = localizer("de");
    let es = localizer("es");
    assert_eq!(de.locale().to_string(), "de");

    let cases: Vec<(ah_l10n::Msg, &str, &str)> = vec![
        (save_draft(), "Save draft", "Entwurf speichern"),
        (replied("Ana"), "Ana replied", "Ana hat geantwortet"),
        (files(1), "1 file", "1 Datei"),
        (files(3), "3 files", "3 Dateien"),
        (open_verb(), "Open", "Öffnen"),
        (msg::fixture::save_status_saved(), "Saved", "Gespeichert"),
        (
            msg::fixture::hunks_selected(1),
            "One hunk selected",
            "Ein Hunk ausgewählt",
        ),
        (
            msg::fixture::hunks_selected(4),
            "4 hunks selected",
            "4 Hunks ausgewählt",
        ),
        (
            msg::fixture::save_title(),
            "Save the draft",
            "Den Entwurf speichern",
        ),
        (msg::fixture::greeting("Ana"), "Hello, Ana!", "Hallo, Ana!"),
    ];
    for (message, english, german) in &cases {
        // Vacuity guard: the fixture's German differs from English.
        assert_ne!(english, german);
        assert_eq!(en.format(message), *english);
        assert_eq!(de.format(message), *german);
    }

    // Selection on a declared argument English does not render.
    assert_eq!(en.format(&online("Ana", "female")), "Ana is online");
    assert_eq!(es.format(&online("Ana", "female")), "Ana está conectada");
    assert_eq!(es.format(&online("Luis", "male")), "Luis está conectado");
    assert_eq!(es.format(&save_draft()), "Guardar borrador");

    // Keys: the literal and the typed ID are keyed per § Message API, Keys.
    assert_eq!(save_draft().catalog_id(), Some("t-5hhb7sf69eyhk"));
    assert_eq!(
        save_draft().key(),
        Some(key::literal_key(None, "Save draft"))
    );
    assert_eq!(
        open_verb().key(),
        Some(key::literal_key(Some("verb"), "Open"))
    );
    assert_eq!(
        files(2).key(),
        Some(key::plural_key(
            None,
            "count",
            "{$count} file",
            "{$count} files"
        ))
    );
    assert_eq!(
        msg::fixture::save_status_saved().key(),
        Some(key::id_key("fixture-save-status-saved"))
    );
    assert_eq!(
        msg::fixture::save_title().key(),
        Some(key::id_key("fixture-save.title"))
    );
}

#[test]
fn ah_l10n_fallback_to_english() {
    let de = localizer("de");
    // Missing in de: the English text, never the ID.
    assert_eq!(de.format(&only_english()), "Only in English");
    assert_eq!(
        de.format(&msg::fixture::only_english()),
        "Only English has this"
    );
    // A fuzzy translation is left out of the compiled catalog.
    assert_eq!(de.format(&msg::fixture::fuzzy_example()), "Fuzzy example");
    // es has literals only: its typed IDs fall back to English.
    let es = localizer("es");
    assert_eq!(es.format(&msg::fixture::save_status_saved()), "Saved");
    // Verbatim text is shown as given.
    assert_eq!(de.format(&ah_l10n::Msg::verbatim("/tmp/a b")), "/tmp/a b");
}

#[test]
fn ah_l10n_no_isolation_marks_in_english() {
    const FSI: char = '\u{2068}';
    const PDI: char = '\u{2069}';
    let en = localizer("en");
    assert_eq!(en.direction(), Direction::LeftToRight);
    let english = en.format(&msg::fixture::greeting("Ana"));
    assert_eq!(english, "Hello, Ana!");
    assert!(!english.contains(FSI) && !english.contains(PDI));
    let de = localizer("de");
    assert!(!de.format(&replied("Ana")).contains(FSI));
    // A right-to-left locale isolates placeables.
    let ar = localizer("ar-XB");
    assert_eq!(ar.direction(), Direction::RightToLeft);
    let mirrored = ar.format(&msg::fixture::greeting("Ana"));
    assert!(mirrored.contains(&format!("{FSI}Ana{PDI}")), "{mirrored:?}");
}

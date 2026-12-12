// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launcher in the interface language (specs/Localization.md § Slint
//! launcher; L10N.F2 launcher_l10n_locale_selection): the `.slint` text from
//! the bundled gettext catalogs and the tray menu from the `launcher`
//! namespace follow the resolved locale; the pseudo-locales are generated
//! catalogs (L10N-AREQ5); `ar-XB` sets the direction global.
//!
//! Runs on Slint's testing backend (`init_no_event_loop`), whose platform and
//! selected translation are per thread, as is `l10n::with_localizer`.

use ah_background::tray::{TrayMenuEntry, TrayMenuSections, tray_menu_entries};
use ah_background::{LauncherController, Locale, l10n};
use i_slint_backend_testing::ElementQuery;
use slint::ComponentHandle as _;

/// Every accessible label and value in the launcher's element tree.
fn tree_texts(controller: &LauncherController) -> Vec<String> {
    let mut texts = Vec::new();
    for element in ElementQuery::from_root(controller.ui_for_test()).match_descendants().find_all()
    {
        for text in [element.accessible_label(), element.accessible_value()].into_iter().flatten() {
            if !text.is_empty() {
                texts.push(text.to_string());
            }
        }
    }
    texts
}

/// The launcher's texts and tray labels, and its direction, in `locale`.
fn render(locale: &str) -> (Vec<String>, Vec<String>, bool) {
    l10n::with_localizer(l10n::for_locale(locale), || {
        let controller = LauncherController::new_for_test().expect("a launcher");
        let rtl = controller.ui_for_test().global::<Locale>().get_right_to_left();
        let tray = tray_menu_entries(&TrayMenuSections::default())
            .into_iter()
            .filter_map(|entry| match entry {
                TrayMenuEntry::Item { label, .. } => Some(label),
                _ => None,
            })
            .collect();
        (tree_texts(&controller), tray, rtl)
    })
}

#[test]
fn launcher_l10n_locale_selection() {
    i_slint_backend_testing::init_no_event_loop();

    let (english, english_tray, english_rtl) = render("en");
    assert!(english.iter().any(|t| t == "Task mode"), "{english:?}");
    assert!(
        english_tray.iter().any(|t| t == "New Task…"),
        "{english_tray:?}"
    );
    assert!(!english_rtl);

    let (german, german_tray, _) = render("de");
    // Vacuity guard: German differs from English for the texts checked.
    assert!(german.iter().any(|t| t == "Aufgabenmodus"), "{german:?}");
    assert!(!german.iter().any(|t| t == "Task mode"), "{german:?}");
    assert!(
        german_tray.iter().any(|t| t == "Neue Aufgabe…"),
        "{german_tray:?}"
    );

    // A locale with no launcher catalog shows the source text.
    let (french, _, _) = render("fr");
    assert!(french.iter().any(|t| t == "Task mode"), "{french:?}");

    // The pseudo-locales are catalogs generated with the shared transforms.
    let (expanded, _, expanded_rtl) = render("en-XA");
    let task_mode = ah_l10n::slint_tr::pseudo_text(ah_l10n::pseudo::Pseudo::EnXA, "Task mode");
    assert!(
        expanded.contains(&task_mode),
        "{task_mode:?} not in {expanded:?}"
    );
    assert!(!expanded_rtl);
    let (mirrored, _, mirrored_rtl) = render("ar-XB");
    assert!(
        mirrored.iter().any(|t| t == "\u{202E}Task mode\u{202C}"),
        "{mirrored:?}"
    );
    assert!(mirrored_rtl, "ar-XB sets Locale.right-to-left");

    // Back in English afterwards: the selection follows the localizer.
    let (again, _, _) = render("en");
    assert!(again.iter().any(|t| t == "Task mode"), "{again:?}");
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The negotiation table of specs/Localization.md § Tests, over an injected
//! environment, so the host's locale never changes the result.

use ah_l10n::negotiate::{negotiate, parse_locale, requested_locales};
use ah_l10n::{LanguageIdentifier, LocaleEnv};

const FIRST_WAVE: &[&str] = &["en", "zh-Hans", "ja", "de", "es", "fr", "pt-BR", "bg"];

fn available() -> Vec<LanguageIdentifier> {
    FIRST_WAVE.iter().map(|t| t.parse().expect("tag")).collect()
}

fn resolve(configured: Option<&str>, env: &LocaleEnv) -> String {
    let chain = negotiate(&requested_locales(configured, env), &available());
    assert_eq!(
        chain.last().map(ToString::to_string).as_deref(),
        Some("en"),
        "chain ends in en"
    );
    chain[0].to_string()
}

fn lang(value: &str) -> LocaleEnv {
    LocaleEnv {
        lang: Some(value.to_string()),
        ..LocaleEnv::default()
    }
}

#[test]
fn ah_l10n_negotiation_table() {
    let table: &[(&str, &str)] = &[
        ("zh-TW", "en"),
        ("zh-HK", "en"),
        ("zh-CN", "zh-Hans"),
        ("zh-SG", "zh-Hans"),
        ("zh", "zh-Hans"),
        ("pt-PT", "pt-BR"),
        ("pt", "pt-BR"),
        ("de-AT", "de"),
        ("de_AT.UTF-8", "de"),
        ("de_DE.UTF-8@euro", "de"),
        ("C.UTF-8", "en"),
        ("C", "en"),
        ("POSIX", "en"),
        ("xx-YY", "en"),
        ("not a tag!", "en"),
        ("bg_BG.UTF-8", "bg"),
        ("ja_JP", "ja"),
    ];
    for (value, expected) in table {
        assert_eq!(resolve(None, &lang(value)), *expected, "LANG={value}");
        assert_eq!(
            resolve(Some(value), &LocaleEnv::default()),
            *expected,
            "locale = {value}"
        );
    }
}

#[test]
fn ah_l10n_negotiation_precedence() {
    let env = LocaleEnv {
        ah_locale: Some("fr".into()),
        lc_all: Some("de_DE.UTF-8".into()),
        lc_messages: Some("ja_JP.UTF-8".into()),
        lang: Some("bg_BG.UTF-8".into()),
        system: vec!["es-ES".into()],
    };
    // The configured value wins over every environment value.
    assert_eq!(resolve(Some("pt-BR"), &env), "pt-BR");
    // `auto` and unset defer to AH_LOCALE.
    assert_eq!(resolve(Some("auto"), &env), "fr");
    assert_eq!(resolve(None, &env), "fr");
    // Then LC_ALL, LC_MESSAGES, LANG, then the system list.
    let env = LocaleEnv {
        ah_locale: None,
        ..env
    };
    assert_eq!(resolve(None, &env), "de");
    let env = LocaleEnv {
        lc_all: None,
        ..env
    };
    assert_eq!(resolve(None, &env), "ja");
    let env = LocaleEnv {
        lc_messages: None,
        ..env
    };
    assert_eq!(resolve(None, &env), "bg");
    let env = LocaleEnv { lang: None, ..env };
    assert_eq!(resolve(None, &env), "es");
    // A configured `C` means English; it does not defer to AH_LOCALE.
    let env = LocaleEnv {
        ah_locale: Some("de".into()),
        ..LocaleEnv::default()
    };
    assert_eq!(resolve(Some("C.UTF-8"), &env), "en");
    assert_eq!(resolve(Some("POSIX"), &env), "en");
    // Nothing at all: English.
    assert_eq!(resolve(None, &LocaleEnv::default()), "en");
}

#[test]
fn ah_l10n_negotiation_chain() {
    let env = LocaleEnv {
        system: vec!["de-AT".into(), "fr-CA".into()],
        ..LocaleEnv::default()
    };
    let chain = negotiate(&requested_locales(None, &env), &available());
    let chain: Vec<String> = chain.iter().map(ToString::to_string).collect();
    assert_eq!(chain, ["de", "fr", "en"]);
    assert_eq!(
        parse_locale("en_US.ISO-8859-1").map(|t| t.to_string()).as_deref(),
        Some("en-US")
    );
    assert_eq!(parse_locale(""), None);
}

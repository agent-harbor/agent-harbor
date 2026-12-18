// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Locale negotiation (specs/Localization.md § Locale negotiation and
//! fallback): the configured value first, then the OS locale, matched against
//! the locales present with `fluent-langneg`'s filtering strategy. No match
//! means `en`.
//!
//! The environment is an injected [`LocaleEnv`], so tests never read the
//! host's locale.

use fluent_langneg::{NegotiationStrategy, negotiate_languages};
use unic_langid::LanguageIdentifier;

/// The source locale every build carries.
pub const SOURCE_LOCALE: &str = "en";

/// A view of the process environment that negotiation reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocaleEnv {
    /// `AH_LOCALE`, the environment form of the `locale` key.
    pub ah_locale: Option<String>,
    /// POSIX `LC_ALL`, `LC_MESSAGES` and `LANG`, in that precedence.
    pub lc_all: Option<String>,
    pub lc_messages: Option<String>,
    pub lang: Option<String>,
    /// The system's preferred languages (macOS and Windows), most preferred first.
    pub system: Vec<String>,
}

impl LocaleEnv {
    /// Reads the current process: `AH_LOCALE` everywhere; on macOS and
    /// Windows the system's preferred languages (`sys-locale`), elsewhere the
    /// POSIX variables.
    pub fn from_process() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let mut env = LocaleEnv {
            ah_locale: var("AH_LOCALE"),
            ..LocaleEnv::default()
        };
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            env.system = sys_locale::get_locales().collect();
        } else {
            env.lc_all = var("LC_ALL");
            env.lc_messages = var("LC_MESSAGES");
            env.lang = var("LANG");
        }
        env
    }

    /// The OS locale request: the first POSIX variable set, else the system list.
    fn os_request(&self) -> Vec<String> {
        let posix = [&self.lc_all, &self.lc_messages, &self.lang]
            .into_iter()
            .flatten()
            .find(|value| !value.is_empty());
        match posix {
            Some(value) => vec![value.clone()],
            None => self.system.clone(),
        }
    }
}

/// Turns a configured, POSIX or platform locale value into a language tag:
/// drops a POSIX encoding (`.UTF-8`) and modifier (`@euro`), maps `C` and
/// `POSIX` to English, and turns `_` into `-`. `None` when it is not a tag.
pub fn parse_locale(value: &str) -> Option<LanguageIdentifier> {
    let value = value.trim();
    let base = value.split(['.', '@']).next().unwrap_or_default();
    if base.is_empty() {
        return None;
    }
    if base == "C" || base == "POSIX" {
        return SOURCE_LOCALE.parse().ok();
    }
    base.replace('_', "-").parse().ok()
}

fn is_auto(value: &str) -> bool {
    value.trim().is_empty() || value.trim().eq_ignore_ascii_case("auto")
}

/// The requested list: the configured value unless it is `auto` or unset,
/// then `AH_LOCALE` likewise, then the OS locale. Unparsable values are skipped.
pub fn requested_locales(configured: Option<&str>, env: &LocaleEnv) -> Vec<LanguageIdentifier> {
    if let Some(value) = configured.filter(|v| !is_auto(v)) {
        if let Some(tag) = parse_locale(value) {
            return vec![tag];
        }
    }
    if let Some(value) = env.ah_locale.as_deref().filter(|v| !is_auto(v)) {
        if let Some(tag) = parse_locale(value) {
            return vec![tag];
        }
    }
    env.os_request().iter().filter_map(|value| parse_locale(value)).collect()
}

/// Matches `requested` against `available` and returns the fallback chain,
/// most preferred first and always ending in `en`.
///
/// `fluent-langneg`'s filtering strategy adds likely subtags only when
/// `unic-langid` is built with `likelysubtags` (this crate enables it).
/// Without them its last step, a language-only range, matches `zh-TW`
/// (Traditional) to `zh-Hans` (Simplified); with them `zh-TW` and `zh-HK`
/// match nothing while `zh-CN`, `pt-PT` and `de-AT` resolve
/// (specs/Localization.md § Locale negotiation and fallback).
pub fn negotiate(
    requested: &[LanguageIdentifier],
    available: &[LanguageIdentifier],
) -> Vec<LanguageIdentifier> {
    let source: LanguageIdentifier = SOURCE_LOCALE.parse().expect("en is a valid tag");
    let matched = negotiate_languages(
        requested,
        available,
        Some(&source),
        NegotiationStrategy::Filtering,
    );
    let mut chain: Vec<LanguageIdentifier> = Vec::new();
    for tag in matched {
        if !chain.contains(tag) {
            chain.push(tag.clone());
        }
    }
    // The English source ends every chain.
    chain.retain(|tag| *tag != source);
    chain.push(source);
    chain
}

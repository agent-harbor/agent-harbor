// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::llm_policy`: the depletion durations of the
//! `[credentials.selection.overdue-boost]` table (`specs/Configuration.md` §
//! "Repository LLM Provider/Account Policy and Credential Switching", the
//! `[credentials.selection.overdue-boost]` entry; `specs/Credentials-Management.md`
//! § "Expiry-weighted ordering", `MAS-AREQ7`).

use ah_config_types::llm_policy::{DepletionDuration, OverdueBoostAgentConfig};

/// A depletion duration displays as its canonical spelling: `d`, `h`, `m`, `s`
/// groups in that order with the zero groups left out, and `0s` for no time at
/// all (the docs of `DepletionDuration` and `DepletionDuration::render`). That
/// is the spelling the setting is written back to a configuration file with,
/// and it reads back as the same span, so a span shown to an operator can be
/// written into `target` or `time-constant` as it is.
#[test]
fn a_depletion_duration_displays_as_its_canonical_spelling() {
    let mut log = crate::TestLog::new("a_depletion_duration_displays_as_its_canonical_spelling");
    for (written, canonical) in [
        ("36h", "1d12h"),
        ("2d", "2d"),
        ("90m", "1h30m"),
        ("3600s", "1h"),
        ("0s", "0s"),
    ] {
        let text = format!("target = \"{written}\"");
        let config: OverdueBoostAgentConfig =
            toml::from_str(&text).expect("a valid overdue-boost agent table");
        let span = config.target.expect("the target is set");
        let shown = span.to_string();
        let rewritten = toml::to_string(&config).expect("the table serializes");
        log.record("written", written);
        log.record("displayed", &shown);
        log.record("written back", &rewritten);
        assert_eq!(
            shown, canonical,
            "a target written {written:?} must display as {canonical:?}"
        );
        assert_eq!(
            rewritten.trim(),
            format!("target = \"{shown}\""),
            "the displayed spelling must be the one the configuration file is written with"
        );
        assert_eq!(
            DepletionDuration::parse(&shown),
            Ok(span),
            "the displayed spelling {shown:?} must read back as the same span"
        );
    }
}

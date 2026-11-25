// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[badges]` section: the daemon-wide settings
//! of the periodic git merge detector (`specs/Configuration.md`
//! § "`[badges]` Section"; `specs/Public-Telemetry-Badges.md` §1 item 5,
//! "Periodic detection"; badge milestone M6, operator decision D7 of
//! 2026-11-24).
//!
//! ```toml
//! [badges]
//! merge-detector-interval = "5m"
//! merge-detector-lookback = "30d"
//! ```
//!
//! The section is machine-wide ([`crate::host_section`]): the daemon (and
//! `ah server start`) reads it from the system, managed and user files only,
//! and both keys are [`crate::policy_floor`] `TrustedScopesOnly` keys. The
//! standalone REST server reads the same type from its own TOML file. Both
//! readers validate with [`BadgesConfig`]'s [`HostSection::validate`], so
//! they cannot accept different values. Every field is an `Option`: the
//! reader's built-in default stands where nothing was set
//! (`ah_rest_server::badge_periodic_merge::DetectorSettings`).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::duration::parse_config_duration;
use crate::host_section::{
    HostSection, HostSectionLayer, ResolvedHostSection, SectionKeyError, resolve_host_section,
};

/// The section's top-level key.
pub const SECTION: &str = "badges";

/// The shortest `merge-detector-interval`: each pass reads every badge
/// owner's request events and the fetcher's tables, and a fetcher round
/// (the only thing that can show a merge) triggers a judgment of its own,
/// so a shorter cadence keeps the database busy for nothing.
pub const MIN_MERGE_DETECTOR_INTERVAL: Duration = Duration::from_secs(10);

/// The longest `merge-detector-lookback`: the badge's longest window
/// (90 days). A request opened earlier counts in no window, so watching it
/// changes no badge.
pub const MAX_MERGE_DETECTOR_LOOKBACK: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// The `[badges]` section of one configuration layer (or of a server's TOML
/// file), as written. Durations are strings in the configuration duration
/// syntax ([`crate::duration`]).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct BadgesConfig {
    /// How often the periodic merge detector folds its candidates again,
    /// runs a full pass and retries undelivered observations; at least 10s
    /// (default 1m). A fetch that moves a watched remote is judged at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_detector_interval: Option<String>,
    /// The oldest request the periodic merge detector watches, by when a
    /// session first opened it; positive and at most 90d (default 90d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_detector_lookback: Option<String>,
}

/// The section after validation: `None` where nothing was set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BadgesSettings {
    /// `merge-detector-interval`.
    pub merge_detector_interval: Option<Duration>,
    /// `merge-detector-lookback`.
    pub merge_detector_lookback: Option<Duration>,
}

fn key_error(field: &str, message: impl Into<String>) -> SectionKeyError {
    SectionKeyError {
        key: format!("{SECTION}.{field}"),
        message: message.into(),
    }
}

/// Parse the duration of `field`.
fn duration(field: &str, raw: Option<&String>) -> Result<Option<Duration>, SectionKeyError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    parse_config_duration(raw)
        .map(Some)
        .map_err(|error| key_error(field, format!("{raw:?}: {error}")))
}

impl HostSection for BadgesConfig {
    const SECTION: &'static str = SECTION;
    type Settings = BadgesSettings;

    fn set_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.merge_detector_interval.is_some() {
            keys.push("badges.merge-detector-interval");
        }
        if self.merge_detector_lookback.is_some() {
            keys.push("badges.merge-detector-lookback");
        }
        keys
    }

    fn overlay(&mut self, higher: &Self) {
        if higher.merge_detector_interval.is_some() {
            self.merge_detector_interval = higher.merge_detector_interval.clone();
        }
        if higher.merge_detector_lookback.is_some() {
            self.merge_detector_lookback = higher.merge_detector_lookback.clone();
        }
    }

    /// Parse both durations and check their bounds: the interval at least
    /// [`MIN_MERGE_DETECTOR_INTERVAL`], the lookback positive and at most
    /// [`MAX_MERGE_DETECTOR_LOOKBACK`].
    fn validate(&self) -> Result<BadgesSettings, SectionKeyError> {
        let interval = duration(
            "merge-detector-interval",
            self.merge_detector_interval.as_ref(),
        )?;
        if let Some(interval) = interval {
            if interval < MIN_MERGE_DETECTOR_INTERVAL {
                return Err(key_error(
                    "merge-detector-interval",
                    format!(
                        "must be at least {}s",
                        MIN_MERGE_DETECTOR_INTERVAL.as_secs()
                    ),
                ));
            }
        }
        let lookback = duration(
            "merge-detector-lookback",
            self.merge_detector_lookback.as_ref(),
        )?;
        if let Some(lookback) = lookback {
            if lookback.is_zero() {
                return Err(key_error(
                    "merge-detector-lookback",
                    "must be a positive duration",
                ));
            }
            if lookback > MAX_MERGE_DETECTOR_LOOKBACK {
                return Err(key_error(
                    "merge-detector-lookback",
                    "must be at most 90d, the badge's longest window",
                ));
            }
        }
        Ok(BadgesSettings {
            merge_detector_interval: interval,
            merge_detector_lookback: lookback,
        })
    }
}

impl BadgesConfig {
    /// [`HostSection::validate`]: the reader's check of a written section.
    pub fn validate(&self) -> Result<BadgesSettings, SectionKeyError> {
        <Self as HostSection>::validate(self)
    }
}

/// One configuration layer's `[badges]` section and its scope.
pub type BadgesLayer = HostSectionLayer<BadgesConfig>;

/// The section as the daemon reads it ([`resolve_badges`]).
pub type ResolvedBadges = ResolvedHostSection<BadgesSettings>;

/// Resolve the daemon's `[badges]` from its configuration's layers (lowest
/// precedence first): only the system, managed and user files are read
/// ([`resolve_host_section`]), every other layer's value is listed as
/// ignored, and a refused value is the error.
pub fn resolve_badges(layers: &[BadgesLayer]) -> Result<ResolvedBadges, SectionKeyError> {
    resolve_host_section(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::{ConfigScopeTier, ScopeRef};

    fn section(text: &str) -> BadgesConfig {
        toml::from_str(text).expect("a valid section")
    }

    #[test]
    fn both_keys_parse_into_their_durations() {
        let settings =
            section("merge-detector-interval = \"5m\"\nmerge-detector-lookback = \"30d\"")
                .validate()
                .expect("valid");
        assert_eq!(
            settings.merge_detector_interval,
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            settings.merge_detector_lookback,
            Some(Duration::from_secs(30 * 86_400))
        );
        assert_eq!(
            BadgesConfig::default().validate(),
            Ok(BadgesSettings::default())
        );
    }

    #[test]
    fn values_out_of_their_bounds_name_their_key() {
        // The bounds themselves are accepted.
        let edges = section("merge-detector-interval = \"10s\"\nmerge-detector-lookback = \"90d\"")
            .validate()
            .expect("the bounds are inside");
        assert_eq!(edges.merge_detector_interval, Some(Duration::from_secs(10)));
        assert_eq!(
            edges.merge_detector_lookback,
            Some(MAX_MERGE_DETECTOR_LOOKBACK)
        );
        for (text, key) in [
            (
                "merge-detector-interval = \"9s\"",
                "badges.merge-detector-interval",
            ),
            (
                "merge-detector-interval = \"0\"",
                "badges.merge-detector-interval",
            ),
            (
                "merge-detector-interval = \"soon\"",
                "badges.merge-detector-interval",
            ),
            (
                "merge-detector-lookback = \"0d\"",
                "badges.merge-detector-lookback",
            ),
            (
                "merge-detector-lookback = \"91d\"",
                "badges.merge-detector-lookback",
            ),
            (
                "merge-detector-lookback = \"\"",
                "badges.merge-detector-lookback",
            ),
        ] {
            let error = section(text).validate().expect_err(text);
            assert_eq!(error.key, key, "{text}");
        }
    }

    #[test]
    fn unknown_keys_and_numbers_are_refused_when_parsed() {
        for text in [
            "merge-detector-intervall = \"5m\"",
            "merge-detector-interval = 300",
            "interval = \"5m\"",
        ] {
            assert!(
                toml::from_str::<BadgesConfig>(text).is_err(),
                "{text} must be refused"
            );
        }
    }

    #[test]
    fn the_daemon_reads_the_section_only_from_host_files() {
        let layer = |tag: &str, tier, text: &str| BadgesLayer {
            scope: ScopeRef::new(tag, tier),
            section: section(text),
        };
        let resolved = resolve_badges(&[
            layer(
                "system",
                ConfigScopeTier::Configured,
                "merge-detector-interval = \"2m\"",
            ),
            layer(
                "user",
                ConfigScopeTier::Configured,
                "merge-detector-lookback = \"30d\"",
            ),
            layer(
                "workspace-file",
                ConfigScopeTier::Configured,
                "merge-detector-interval = \"10s\"",
            ),
            layer(
                "repo",
                ConfigScopeTier::Untrusted,
                // Out of range, and ignored with its layer rather than
                // refused: a repository cannot stop the user's detector.
                "merge-detector-lookback = \"0d\"",
            ),
            layer(
                "environment",
                ConfigScopeTier::InvokingUser,
                "merge-detector-interval = \"15s\"",
            ),
            layer(
                "command-line",
                ConfigScopeTier::InvokingUser,
                "merge-detector-lookback = \"1d\"",
            ),
        ])
        .expect("valid");
        assert_eq!(
            resolved.settings.merge_detector_interval,
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            resolved.settings.merge_detector_lookback,
            Some(Duration::from_secs(30 * 86_400))
        );
        let ignored: Vec<(&str, &str)> = resolved
            .ignored
            .iter()
            .map(|ignored| (ignored.key, ignored.scope.as_str()))
            .collect();
        assert_eq!(
            ignored,
            vec![
                ("badges.merge-detector-interval", "workspace-file"),
                ("badges.merge-detector-lookback", "repo"),
                ("badges.merge-detector-interval", "environment"),
                ("badges.merge-detector-lookback", "command-line"),
            ]
        );
    }
}

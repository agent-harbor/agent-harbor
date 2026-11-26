// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[vcs-activity-metrics]` section: the
//! machine-wide settings of the VCS activity metrics consumer
//! (`specs/Configuration.md` § "`[vcs-activity-metrics]` Section";
//! `specs/VCS-Activity-Metrics.md` § "Configuration"; milestone VAM-M1).
//!
//! ```toml
//! [vcs-activity-metrics]
//! enabled = true
//! exclude-repos = ["github.com/some-client/*"]
//! max-commits-per-pass = 2000
//! min-pass-interval = "5m"
//! ```
//!
//! The section is machine-wide ([`crate::host_section`]): the daemon (and
//! `ah server start`) reads it from the system, managed and user files only,
//! and every key is a [`crate::policy_floor`] `TrustedScopesOnly` key. The
//! daemon computes one set of counts for the whole host, so no workspace or
//! repository file may switch it on or widen what it counts
//! (`specs/VCS-Activity-Metrics.md` § "Configuration": `host` scope). The
//! standalone REST server reads the same type from its own TOML file. Both
//! readers validate with [`VcsActivityMetricsConfig`]'s
//! [`HostSection::validate`], so they cannot accept different values. Every
//! field is an `Option`: the reader's built-in default stands where nothing
//! was set (`ah_vcs_activity::EngineSettings`; counting is off by default,
//! decided 2026-11-26, spec Q10).
//!
//! VAM-M1 reads the keys the local counting needs. The export, author and
//! series-bound keys of the spec's table arrive with the milestones that use
//! them (VAM-M2, VAM-M3, VAM-M4); until then a file that sets one is refused
//! as an unknown key rather than silently ignored.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::duration::parse_config_duration;
use crate::host_section::{
    HostSection, HostSectionLayer, ResolvedHostSection, SectionKeyError, resolve_host_section,
};

/// The section's top-level key.
pub const SECTION: &str = "vcs-activity-metrics";

/// The shortest `min-pass-interval`: a pass reads every counted remote's
/// branch tips and recomputes every series, so a shorter interval keeps the
/// mirrors and the database busy for nothing (a fetch round, the only thing
/// that changes a remote, runs at most every minute on a server).
pub const MIN_PASS_INTERVAL: Duration = Duration::from_secs(10);

/// The most `max-commits-per-pass`: a bound on what one pass reads (each
/// commit is diffed once; the 90-day window of a busy monorepo is tens of
/// thousands of commits, which first enablement reads over several passes).
pub const MAX_COMMITS_PER_PASS: u32 = 100_000;

/// The `[vcs-activity-metrics]` section of one configuration layer (or of a
/// server's TOML file), as written.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct VcsActivityMetricsConfig {
    /// Count every author's commits and lines from the repository state
    /// fetcher's mirrors at all, the local `ah vcs-activity` report included
    /// (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Repositories counted, as globs over their canonical form
    /// (github.com/org/*; `*` stays within one path component, `**` crosses
    /// them); default ["**"].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_repos: Option<Vec<String>>,
    /// Repositories never counted, as globs over their canonical form
    /// (default none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_repos: Option<Vec<String>>,
    /// The most commits a pass reads (diffs), 1 to 100000 (default 2000); the
    /// rest wait for the next pass and are reported as backlog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100000))]
    pub max_commits_per_pass: Option<u32>,
    /// The least time between two passes, at least 10s (default 5m).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_pass_interval: Option<String>,
}

/// The section after validation: `None` where nothing was set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VcsActivityMetricsSettings {
    /// `enabled`.
    pub enabled: Option<bool>,
    /// `include-repos`, no entry empty.
    pub include_repos: Option<Vec<String>>,
    /// `exclude-repos`, no entry empty.
    pub exclude_repos: Option<Vec<String>>,
    /// `max-commits-per-pass`.
    pub max_commits_per_pass: Option<u32>,
    /// `min-pass-interval`.
    pub min_pass_interval: Option<Duration>,
}

fn key_error(field: &str, message: impl Into<String>) -> SectionKeyError {
    SectionKeyError {
        key: format!("{SECTION}.{field}"),
        message: message.into(),
    }
}

/// Check that no entry of `field` is empty. The glob syntax itself
/// (<https://docs.rs/glob/0.3/glob/struct.Pattern.html>, the repository
/// state fetcher's) is checked where the patterns are compiled
/// (`ah_vcs_activity::EngineSettings::check_globs`, which every reader runs
/// after this), so this crate needs no glob dependency of its own. A
/// malformed pattern is refused rather than dropped: a dropped
/// `exclude-repos` entry would count what the user excluded.
fn globs(field: &str, raw: Option<&Vec<String>>) -> Result<Option<Vec<String>>, SectionKeyError> {
    let Some(patterns) = raw else {
        return Ok(None);
    };
    for pattern in patterns {
        if pattern.trim().is_empty() {
            return Err(key_error(field, "an entry is empty"));
        }
    }
    Ok(Some(patterns.clone()))
}

impl HostSection for VcsActivityMetricsConfig {
    const SECTION: &'static str = SECTION;
    type Settings = VcsActivityMetricsSettings;

    fn set_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.enabled.is_some() {
            keys.push("vcs-activity-metrics.enabled");
        }
        if self.include_repos.is_some() {
            keys.push("vcs-activity-metrics.include-repos");
        }
        if self.exclude_repos.is_some() {
            keys.push("vcs-activity-metrics.exclude-repos");
        }
        if self.max_commits_per_pass.is_some() {
            keys.push("vcs-activity-metrics.max-commits-per-pass");
        }
        if self.min_pass_interval.is_some() {
            keys.push("vcs-activity-metrics.min-pass-interval");
        }
        keys
    }

    fn overlay(&mut self, higher: &Self) {
        if higher.enabled.is_some() {
            self.enabled = higher.enabled;
        }
        if higher.include_repos.is_some() {
            self.include_repos = higher.include_repos.clone();
        }
        if higher.exclude_repos.is_some() {
            self.exclude_repos = higher.exclude_repos.clone();
        }
        if higher.max_commits_per_pass.is_some() {
            self.max_commits_per_pass = higher.max_commits_per_pass;
        }
        if higher.min_pass_interval.is_some() {
            self.min_pass_interval = higher.min_pass_interval.clone();
        }
    }

    /// Check the globs, the commit bound (1 to [`MAX_COMMITS_PER_PASS`]) and
    /// the interval (at least [`MIN_PASS_INTERVAL`]).
    fn validate(&self) -> Result<VcsActivityMetricsSettings, SectionKeyError> {
        let include_repos = globs("include-repos", self.include_repos.as_ref())?;
        let exclude_repos = globs("exclude-repos", self.exclude_repos.as_ref())?;
        if let Some(bound) = self.max_commits_per_pass {
            if bound == 0 || bound > MAX_COMMITS_PER_PASS {
                return Err(key_error(
                    "max-commits-per-pass",
                    format!("must be between 1 and {MAX_COMMITS_PER_PASS}"),
                ));
            }
        }
        let min_pass_interval = match &self.min_pass_interval {
            None => None,
            Some(raw) => {
                let interval = parse_config_duration(raw)
                    .map_err(|error| key_error("min-pass-interval", format!("{raw:?}: {error}")))?;
                if interval < MIN_PASS_INTERVAL {
                    return Err(key_error(
                        "min-pass-interval",
                        format!("must be at least {}s", MIN_PASS_INTERVAL.as_secs()),
                    ));
                }
                Some(interval)
            }
        };
        Ok(VcsActivityMetricsSettings {
            enabled: self.enabled,
            include_repos,
            exclude_repos,
            max_commits_per_pass: self.max_commits_per_pass,
            min_pass_interval,
        })
    }
}

impl VcsActivityMetricsConfig {
    /// [`HostSection::validate`]: the reader's check of a written section.
    pub fn validate(&self) -> Result<VcsActivityMetricsSettings, SectionKeyError> {
        <Self as HostSection>::validate(self)
    }
}

/// One configuration layer's `[vcs-activity-metrics]` section and its scope.
pub type VcsActivityMetricsLayer = HostSectionLayer<VcsActivityMetricsConfig>;

/// The section as the daemon reads it ([`resolve_vcs_activity_metrics`]).
pub type ResolvedVcsActivityMetrics = ResolvedHostSection<VcsActivityMetricsSettings>;

/// Resolve the daemon's `[vcs-activity-metrics]` from its configuration's
/// layers (lowest precedence first): only the system, managed and user files
/// are read ([`resolve_host_section`]), every other layer's value is listed
/// as ignored, and a refused value is the error.
pub fn resolve_vcs_activity_metrics(
    layers: &[VcsActivityMetricsLayer],
) -> Result<ResolvedVcsActivityMetrics, SectionKeyError> {
    resolve_host_section(layers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(text: &str) -> VcsActivityMetricsConfig {
        toml::from_str(text).expect("a valid section")
    }

    #[test]
    fn every_key_parses_and_an_empty_section_sets_nothing() {
        let settings = section(
            "enabled = true\ninclude-repos = [\"github.com/acme/**\"]\n\
             exclude-repos = [\"github.com/acme/secret\"]\nmax-commits-per-pass = 50\n\
             min-pass-interval = \"10m\"",
        )
        .validate()
        .expect("valid");
        assert_eq!(settings.enabled, Some(true));
        assert_eq!(
            settings.include_repos.as_deref(),
            Some(&["github.com/acme/**".to_string()][..])
        );
        assert_eq!(settings.max_commits_per_pass, Some(50));
        assert_eq!(settings.min_pass_interval, Some(Duration::from_secs(600)));
        assert_eq!(
            VcsActivityMetricsConfig::default().validate(),
            Ok(VcsActivityMetricsSettings::default())
        );
    }

    #[test]
    fn values_out_of_their_bounds_name_their_key() {
        for (text, key) in [
            (
                "max-commits-per-pass = 0",
                "vcs-activity-metrics.max-commits-per-pass",
            ),
            (
                "max-commits-per-pass = 100001",
                "vcs-activity-metrics.max-commits-per-pass",
            ),
            (
                "min-pass-interval = \"9s\"",
                "vcs-activity-metrics.min-pass-interval",
            ),
            (
                "min-pass-interval = \"soon\"",
                "vcs-activity-metrics.min-pass-interval",
            ),
            (
                "include-repos = [\"\"]",
                "vcs-activity-metrics.include-repos",
            ),
            (
                "exclude-repos = [\" \"]",
                "vcs-activity-metrics.exclude-repos",
            ),
        ] {
            let error = section(text).validate().expect_err(text);
            assert_eq!(error.key, key, "{text}");
        }
    }

    #[test]
    fn keys_of_later_milestones_and_misspellings_are_refused_when_parsed() {
        for text in [
            "export = [\"otlp\"]",
            "unresolved-authors = \"other\"",
            "enable = true",
            "min-pass-interval = 300",
        ] {
            assert!(
                toml::from_str::<VcsActivityMetricsConfig>(text).is_err(),
                "{text} must be refused"
            );
        }
    }
}

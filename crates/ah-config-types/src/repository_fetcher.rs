// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[repository-fetcher]` section
//! (`specs/Configuration.md` § "`[repository-fetcher]` Section";
//! `specs/Repository-State-Fetcher.md` § "Configuration"; RSF-M1 stage 4).
//!
//! ```toml
//! [repository-fetcher]
//! interval = "5m"
//! dormant-interval = "1h"
//! exclude = ["github.com/some-org/*", "~/scratch/**"]
//! mirror-location = "reprobuild-clones"
//! ```
//!
//! Two readers share this section's type and its validation
//! ([`RepositoryFetcherConfig::validate`]), so they cannot accept different
//! values:
//!
//! * the **daemon** (and `ah server start`) reads it from the user's `ah`
//!   configuration through [`resolve_repository_fetcher`]. Every key is
//!   `host` scope ([`crate::key_scopes`]; `specs/Configuration.md` § "Key
//!   scopes"), process input not admitted, so the loader takes it only from
//!   the system, managed and user files and reports a value any other layer
//!   set: the daemon is not a per-workspace process, and an enrolled
//!   workspace's file or a database layer is no more the user's say over a
//!   machine-wide background job than a repository's file is. Every key is
//!   also a [`crate::policy_floor`] `TrustedScopesOnly` key.
//! * the **REST server** reads it from its own TOML file
//!   (`ah_rest_server::config::TomlConfig`), with unknown keys refused.
//!
//! Every field is an `Option`: `None` means "not set here", and the built-in
//! default of the reader stands (the daemon's and a server's differ:
//! `interval` and `filter`), so this crate holds no defaults of its own. The
//! reader that owns the defaults is `ah_repository_fetcher::FetcherConfig`.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::duration::parse_config_duration;
use crate::host_section::{
    HostSection, HostSectionLayer, ResolvedHostSection, SectionKeyError, resolve_host_section,
};

/// The section's top-level key.
pub const SECTION: &str = "repository-fetcher";

/// `repository-fetcher.filter`: the partial-clone filter of daemon-owned
/// mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum FetcherFilter {
    /// Commits and trees only; blobs fetched on demand
    /// (<https://git-scm.com/docs/partial-clone>).
    #[serde(rename = "blob:none")]
    BlobNone,
    /// Every object (full mirrors).
    #[serde(rename = "none")]
    None,
}

/// `repository-fetcher.mirror-location`: where remotes are fetched to
/// (`specs/Repository-State-Fetcher.md` § "Where it fetches").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FetcherMirrorLocation {
    /// Daemon-owned bare mirrors.
    Daemon,
    /// The user's existing Reprobuild clone caches, with daemon-owned mirrors
    /// for the remotes that have none. Refused on a multi-tenant server.
    ReprobuildClones,
}

/// The `[repository-fetcher]` section of one configuration layer (or of a
/// server's TOML file), as written.
///
/// Durations are strings in the configuration duration syntax
/// ([`crate::duration`]: `45s`, `30m`, `2h`, `7d`, a bare number of
/// seconds); [`Self::validate`] parses them and checks every range.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct RepositoryFetcherConfig {
    /// Background fetching (default on). Off: no rounds; the model keeps its
    /// last state, shown as not being refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Round interval of an active remote, a positive duration (default 5m on
    /// the daemon, 1m on a server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    /// Round interval of a dormant remote, a positive duration (default 1h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dormant_interval: Option<String>,
    /// How recently a checkout must have been used for its remotes to be
    /// active, a positive duration (default 7d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_window: Option<String>,
    /// Rounds at once, at least 1 (default 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_concurrent: Option<u32>,
    /// Rounds at once against one host, at least 1 (default 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_per_host: Option<u32>,
    /// Kill a probe after this; also the longest wait for a Reprobuild pool's
    /// lock. A positive duration (default 60s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_timeout: Option<String>,
    /// Kill a fetch after this, a positive duration (default 10m).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_timeout: Option<String>,
    /// Longest wait after failures, a positive duration (default 1h).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_backoff: Option<String>,
    /// Partial-clone filter of daemon-owned mirrors (default blob:none on the
    /// daemon, none on a server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<FetcherFilter>,
    /// Remotes (canonical form, e.g. github.com/org/*) or local paths never
    /// fetched (default none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// Delete a daemon-owned mirror (or, in a Reprobuild pool, the fetcher's
    /// own refs) whose remote has been out of the set this long. A positive
    /// duration (default 30d).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_retention: Option<String>,
    /// Where remotes are fetched: daemon-owned bare mirrors, or the user's
    /// existing Reprobuild clone caches (default daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_location: Option<FetcherMirrorLocation>,
    /// The absolute path of the .../reprobuild/clones directory for
    /// reprobuild-clones (default: Reprobuild's cache-root resolution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reprobuild_clones_root: Option<String>,
}

/// A `[repository-fetcher]` key whose value is out of range or malformed.
pub type RepositoryFetcherKeyError = SectionKeyError;

/// The section after validation: every value typed, `None` where nothing was
/// set (the reader's default stands).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryFetcherSettings {
    /// `enabled`.
    pub enabled: Option<bool>,
    /// `interval`.
    pub interval: Option<Duration>,
    /// `dormant-interval`.
    pub dormant_interval: Option<Duration>,
    /// `active-window`.
    pub active_window: Option<Duration>,
    /// `max-concurrent`.
    pub max_concurrent: Option<u32>,
    /// `max-per-host`.
    pub max_per_host: Option<u32>,
    /// `probe-timeout`.
    pub probe_timeout: Option<Duration>,
    /// `fetch-timeout`.
    pub fetch_timeout: Option<Duration>,
    /// `max-backoff`.
    pub max_backoff: Option<Duration>,
    /// `filter`.
    pub filter: Option<FetcherFilter>,
    /// `exclude` (glob syntax is checked by the fetcher, which compiles them).
    pub exclude: Option<Vec<String>>,
    /// `mirror-retention`.
    pub mirror_retention: Option<Duration>,
    /// `mirror-location`.
    pub mirror_location: Option<FetcherMirrorLocation>,
    /// `reprobuild-clones-root`, an absolute path.
    pub reprobuild_clones_root: Option<PathBuf>,
}

fn key_error(field: &str, message: impl Into<String>) -> RepositoryFetcherKeyError {
    RepositoryFetcherKeyError {
        key: format!("{SECTION}.{field}"),
        message: message.into(),
    }
}

/// Parse a positive duration of `field`.
fn positive_duration(
    field: &str,
    raw: Option<&String>,
) -> Result<Option<Duration>, RepositoryFetcherKeyError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let duration = parse_config_duration(raw)
        .map_err(|error| key_error(field, format!("{raw:?}: {error}")))?;
    if duration.is_zero() {
        return Err(key_error(field, "must be a positive duration"));
    }
    Ok(Some(duration))
}

/// Check a count of `field` is at least 1.
fn at_least_one(field: &str, value: Option<u32>) -> Result<Option<u32>, RepositoryFetcherKeyError> {
    match value {
        Some(0) => Err(key_error(field, "must be at least 1")),
        other => Ok(other),
    }
}

impl RepositoryFetcherConfig {
    /// Parse every duration and check every range. The first refused key is
    /// the error.
    ///
    /// Ranges: see [`HostSection::validate`] below.
    pub fn validate(&self) -> Result<RepositoryFetcherSettings, RepositoryFetcherKeyError> {
        <Self as HostSection>::validate(self)
    }

    /// The dotted keys this section sets, in declaration order.
    pub fn set_keys(&self) -> Vec<&'static str> {
        <Self as HostSection>::set_keys(self)
    }
}

impl HostSection for RepositoryFetcherConfig {
    const SECTION: &'static str = SECTION;
    type Settings = RepositoryFetcherSettings;

    /// Parse every duration and check every range. The first refused key is
    /// the error.
    ///
    /// Ranges: every duration positive (a zero interval would fetch at every
    /// scheduler pass, a zero timeout would kill every round, a zero
    /// retention would delete a mirror the moment its remote left the set);
    /// `max-concurrent` and `max-per-host` at least 1; `exclude` entries not
    /// empty; `reprobuild-clones-root` absolute, so its meaning does not
    /// depend on the directory the daemon was started from.
    fn validate(&self) -> Result<RepositoryFetcherSettings, RepositoryFetcherKeyError> {
        let exclude = match &self.exclude {
            Some(patterns) => {
                if let Some(empty) = patterns.iter().position(|pattern| pattern.trim().is_empty()) {
                    return Err(key_error(
                        "exclude",
                        format!("entry {empty} is empty; an empty pattern matches nothing"),
                    ));
                }
                Some(patterns.clone())
            }
            None => None,
        };
        let reprobuild_clones_root = match &self.reprobuild_clones_root {
            Some(root) => {
                let path = PathBuf::from(root);
                if !path.is_absolute() {
                    return Err(key_error(
                        "reprobuild-clones-root",
                        format!("{root:?} is not an absolute path"),
                    ));
                }
                Some(path)
            }
            None => None,
        };
        Ok(RepositoryFetcherSettings {
            enabled: self.enabled,
            interval: positive_duration("interval", self.interval.as_ref())?,
            dormant_interval: positive_duration(
                "dormant-interval",
                self.dormant_interval.as_ref(),
            )?,
            active_window: positive_duration("active-window", self.active_window.as_ref())?,
            max_concurrent: at_least_one("max-concurrent", self.max_concurrent)?,
            max_per_host: at_least_one("max-per-host", self.max_per_host)?,
            probe_timeout: positive_duration("probe-timeout", self.probe_timeout.as_ref())?,
            fetch_timeout: positive_duration("fetch-timeout", self.fetch_timeout.as_ref())?,
            max_backoff: positive_duration("max-backoff", self.max_backoff.as_ref())?,
            filter: self.filter,
            exclude,
            mirror_retention: positive_duration(
                "mirror-retention",
                self.mirror_retention.as_ref(),
            )?,
            mirror_location: self.mirror_location,
            reprobuild_clones_root,
        })
    }

    /// The dotted keys this section sets, in declaration order.
    fn set_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        let mut note = |set: bool, key: &'static str| {
            if set {
                keys.push(key);
            }
        };
        note(self.enabled.is_some(), "repository-fetcher.enabled");
        note(self.interval.is_some(), "repository-fetcher.interval");
        note(
            self.dormant_interval.is_some(),
            "repository-fetcher.dormant-interval",
        );
        note(
            self.active_window.is_some(),
            "repository-fetcher.active-window",
        );
        note(
            self.max_concurrent.is_some(),
            "repository-fetcher.max-concurrent",
        );
        note(
            self.max_per_host.is_some(),
            "repository-fetcher.max-per-host",
        );
        note(
            self.probe_timeout.is_some(),
            "repository-fetcher.probe-timeout",
        );
        note(
            self.fetch_timeout.is_some(),
            "repository-fetcher.fetch-timeout",
        );
        note(self.max_backoff.is_some(), "repository-fetcher.max-backoff");
        note(self.filter.is_some(), "repository-fetcher.filter");
        note(self.exclude.is_some(), "repository-fetcher.exclude");
        note(
            self.mirror_retention.is_some(),
            "repository-fetcher.mirror-retention",
        );
        note(
            self.mirror_location.is_some(),
            "repository-fetcher.mirror-location",
        );
        note(
            self.reprobuild_clones_root.is_some(),
            "repository-fetcher.reprobuild-clones-root",
        );
        keys
    }

    /// Lay `higher` over `self`, key by key: a key `higher` sets replaces
    /// this one's, the rest stay (ordinary configuration precedence within
    /// the scopes the reader accepts).
    fn overlay(&mut self, higher: &Self) {
        macro_rules! take {
            ($($field:ident),+) => {
                $( if higher.$field.is_some() { self.$field = higher.$field.clone(); } )+
            };
        }
        take!(
            enabled,
            interval,
            dormant_interval,
            active_window,
            max_concurrent,
            max_per_host,
            probe_timeout,
            fetch_timeout,
            max_backoff,
            filter,
            exclude,
            mirror_retention,
            mirror_location,
            reprobuild_clones_root
        );
    }
}

/// One configuration layer's `[repository-fetcher]` section and the scope it
/// came from, lowest precedence first in a slice.
pub type RepositoryFetcherLayer = HostSectionLayer<RepositoryFetcherConfig>;

/// The section as the daemon reads it ([`resolve_repository_fetcher`]).
pub type ResolvedRepositoryFetcher = ResolvedHostSection<RepositoryFetcherSettings>;

/// Resolve the daemon's `[repository-fetcher]` from its configuration's
/// layers (lowest precedence first, as `config_core::Resolved::layers` lists
/// them): the shared machine-wide rule ([`resolve_host_section`]). The
/// loader has already removed every value a layer the section's `host` scope
/// does not admit set; a refused value is the error, so a reader never runs
/// on a value the user did not write (an `exclude` silently dropped would
/// fetch what the user excluded).
pub fn resolve_repository_fetcher(
    layers: &[RepositoryFetcherLayer],
) -> Result<ResolvedRepositoryFetcher, RepositoryFetcherKeyError> {
    resolve_host_section(layers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::{ConfigScopeTier, ScopeRef};

    fn layer(tag: &str, tier: ConfigScopeTier, toml_text: &str) -> RepositoryFetcherLayer {
        RepositoryFetcherLayer {
            scope: ScopeRef::new(tag, tier),
            section: toml::from_str(toml_text).expect("a valid section"),
        }
    }

    #[test]
    fn every_key_parses_into_its_typed_value() {
        let section: RepositoryFetcherConfig = toml::from_str(
            r#"
            enabled = false
            interval = "2m"
            dormant-interval = "3h"
            active-window = "14d"
            max-concurrent = 8
            max-per-host = 3
            probe-timeout = "30s"
            fetch-timeout = "20m"
            max-backoff = "2h"
            filter = "none"
            exclude = ["github.com/some-org/*", "~/scratch/**"]
            mirror-retention = "60d"
            mirror-location = "reprobuild-clones"
            reprobuild-clones-root = "/var/cache/reprobuild/clones"
            "#,
        )
        .expect("parses");
        let settings = section.validate().expect("valid");
        assert_eq!(settings.enabled, Some(false));
        assert_eq!(settings.interval, Some(Duration::from_secs(120)));
        assert_eq!(
            settings.dormant_interval,
            Some(Duration::from_secs(3 * 3600))
        );
        assert_eq!(
            settings.active_window,
            Some(Duration::from_secs(14 * 86_400))
        );
        assert_eq!(settings.max_concurrent, Some(8));
        assert_eq!(settings.max_per_host, Some(3));
        assert_eq!(settings.probe_timeout, Some(Duration::from_secs(30)));
        assert_eq!(settings.fetch_timeout, Some(Duration::from_secs(1200)));
        assert_eq!(settings.max_backoff, Some(Duration::from_secs(7200)));
        assert_eq!(settings.filter, Some(FetcherFilter::None));
        assert_eq!(
            settings.exclude.as_deref(),
            Some(
                &[
                    "github.com/some-org/*".to_string(),
                    "~/scratch/**".to_string()
                ][..]
            )
        );
        assert_eq!(
            settings.mirror_retention,
            Some(Duration::from_secs(60 * 86_400))
        );
        assert_eq!(
            settings.mirror_location,
            Some(FetcherMirrorLocation::ReprobuildClones)
        );
        assert_eq!(
            settings.reprobuild_clones_root,
            Some(PathBuf::from("/var/cache/reprobuild/clones"))
        );
        assert_eq!(section.set_keys().len(), 14, "every key is accounted for");
    }

    #[test]
    fn an_empty_section_sets_nothing() {
        let settings = RepositoryFetcherConfig::default().validate().expect("valid");
        assert_eq!(settings, RepositoryFetcherSettings::default());
    }

    #[test]
    fn out_of_range_and_malformed_values_name_their_key() {
        for (text, key) in [
            (r#"interval = "0""#, "repository-fetcher.interval"),
            (r#"interval = "5x""#, "repository-fetcher.interval"),
            (
                r#"dormant-interval = "1h30m""#,
                "repository-fetcher.dormant-interval",
            ),
            (r#"active-window = """#, "repository-fetcher.active-window"),
            ("max-concurrent = 0", "repository-fetcher.max-concurrent"),
            ("max-per-host = 0", "repository-fetcher.max-per-host"),
            (
                r#"probe-timeout = "0s""#,
                "repository-fetcher.probe-timeout",
            ),
            (
                r#"fetch-timeout = "-1m""#,
                "repository-fetcher.fetch-timeout",
            ),
            (r#"max-backoff = "0m""#, "repository-fetcher.max-backoff"),
            (
                r#"mirror-retention = "0d""#,
                "repository-fetcher.mirror-retention",
            ),
            (
                r#"exclude = ["github.com/a/*", " "]"#,
                "repository-fetcher.exclude",
            ),
            (
                r#"reprobuild-clones-root = "relative/clones""#,
                "repository-fetcher.reprobuild-clones-root",
            ),
        ] {
            let section: RepositoryFetcherConfig = toml::from_str(text).expect(text);
            let error = section.validate().expect_err(text);
            assert_eq!(error.key, key, "{text}");
        }
    }

    #[test]
    fn unknown_keys_and_values_are_refused_when_parsed() {
        for text in [
            "intervall = \"5m\"",
            "filter = \"tree:0\"",
            "mirror-location = \"reprobuild\"",
            "max-concurrent = -1",
            "interval = 300",
        ] {
            assert!(
                toml::from_str::<RepositoryFetcherConfig>(text).is_err(),
                "{text} must be refused"
            );
        }
    }

    /// Every key of the section is `host` scope with no process input, so
    /// the loader takes it only from the system, managed and user files
    /// (`specs/Configuration.md` § "The declaration"); the loader's refusal
    /// is `config-core`'s `tests/key_scopes.rs` and this crate's
    /// `tests/repository_fetcher.rs`.
    #[test]
    fn every_key_is_declared_host_without_process_input() {
        use crate::key_scopes::{KeyScope, LayerClass, entry_for};
        let section = RepositoryFetcherConfig {
            enabled: Some(true),
            interval: Some("5m".into()),
            dormant_interval: Some("1h".into()),
            active_window: Some("7d".into()),
            max_concurrent: Some(1),
            max_per_host: Some(1),
            probe_timeout: Some("1m".into()),
            fetch_timeout: Some("1m".into()),
            max_backoff: Some("1h".into()),
            filter: Some(FetcherFilter::None),
            exclude: Some(Vec::new()),
            mirror_retention: Some("30d".into()),
            mirror_location: Some(FetcherMirrorLocation::Daemon),
            reprobuild_clones_root: Some("/clones".into()),
        };
        assert_eq!(section.set_keys().len(), 14);
        for key in section.set_keys() {
            let entry = entry_for(key);
            assert!(entry.scope.is_daemon_wide(), "{key}");
            assert!(entry.admits(LayerClass::Host), "{key}");
            assert!(!entry.admits(LayerClass::ProcessInput), "{key}");
            assert!(!entry.admits(LayerClass::OrganizationDatabase), "{key}");
            assert!(!entry.admits(LayerClass::WorkspaceOrRepository), "{key}");
        }
        assert_eq!(
            entry_for("repository-fetcher.exclude").scope,
            KeyScope::HostNarrowable
        );
    }

    #[test]
    fn a_higher_accepted_layer_overrides_key_by_key() {
        // The layers arrive already masked by `config-core` (a key a lower
        // layer pinned is absent from every higher one), so plain precedence
        // over what is left is the pinned value; a managed file's pin of its
        // own `interval` is not replaced by the system file's.
        let layers = vec![
            layer(
                "system",
                ConfigScopeTier::Configured,
                "enabled = false\ninterval = \"10m\"",
            ),
            layer("managed", ConfigScopeTier::Configured, "interval = \"3m\""),
            layer("user", ConfigScopeTier::Configured, "max-per-host = 1"),
        ];
        let resolved = resolve_repository_fetcher(&layers).expect("valid");
        assert_eq!(resolved.settings.enabled, Some(false));
        assert_eq!(resolved.settings.interval, Some(Duration::from_secs(180)));
        assert_eq!(resolved.settings.max_per_host, Some(1));
    }

    #[test]
    fn a_malformed_value_in_an_accepted_layer_is_an_error_not_a_default() {
        let layers = vec![layer(
            "user",
            ConfigScopeTier::Configured,
            "fetch-timeout = \"0\"",
        )];
        let error = resolve_repository_fetcher(&layers).expect_err("refused");
        assert_eq!(error.key, "repository-fetcher.fetch-timeout");
        // A malformed value in a layer the daemon does not read never reaches
        // this function: the loader removes it with the layer's other values
        // of the section (`tests/repository_fetcher.rs`,
        // `a_repositorys_malformed_value_does_not_stop_the_daemons_fetcher`).
    }
}

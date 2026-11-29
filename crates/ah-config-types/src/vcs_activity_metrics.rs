// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[vcs-activity-metrics]` section: the
//! machine-wide settings of the VCS activity metrics consumer
//! (`specs/Configuration.md` § "`[vcs-activity-metrics]` Section";
//! `specs/VCS-Activity-Metrics.md` § "Configuration"; milestones VAM-M1,
//! VAM-M2 and VAM-M3).
//!
//! ```toml
//! [vcs-activity-metrics]
//! enabled = true
//! export = ["otlp"]
//! exclude-repos = ["github.com/some-client/*"]
//! unresolved-authors = "other"
//! max-series = 20000
//! refresh-interval = "60s"
//!
//! [vcs-activity-metrics.authors.zahary]
//! display-name = "Zahary"
//! emails = ["zahary@example.com", "12345+zah@users.noreply.github.com"]
//! ssh-keys = ["SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM"]
//! openpgp-keys = ["98495F57B1A58A5CEECCCA7379382D0B41C919BA"]
//! forge-accounts = ["github:12345"]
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
//! VAM-M1 reads the keys the local counting needs; VAM-M2 adds the export,
//! series-bound and author-label keys (`export`, `refresh-interval`,
//! `max-series`, `unresolved-authors`, `include-authors`,
//! `exclude-authors`); VAM-M3 adds the author registry's configuration
//! source, the `[vcs-activity-metrics.authors.<key>]` tables
//! ([`VcsActivityAuthorConfig`]), whose features are normalized here
//! ([`normalize_email`], [`normalize_openpgp_key`],
//! [`normalize_ssh_fingerprint`], [`normalize_forge_account`]) so the
//! registry compares them with what a commit carries. The key of a later
//! milestone (`forge-import`, VAM-M4) is still refused as an unknown key
//! rather than silently ignored, and so is `export = ["prometheus"]` until
//! the daemon's Prometheus surface exists (VAM-M5).

use std::collections::BTreeMap;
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

/// The shortest `refresh-interval`: re-recording every series more often
/// than the exporter's own export cycle (5 s by default) sends nothing new.
pub const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// `refresh-interval` must stay below this: a Prometheus backend stops
/// returning a series it has had no sample for in its lookback window, five
/// minutes by default
/// (<https://prometheus.io/docs/prometheus/latest/querying/basics/#staleness>).
pub const LOOKBACK: Duration = Duration::from_secs(5 * 60);

/// A surface the series are exported to (`export`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ExportSurface {
    /// The daemon's OTLP exporter (`[telemetry.otel]`).
    Otlp,
    /// The daemon's Prometheus surface; refused until it exists (VAM-M5).
    Prometheus,
}

/// How an author the registry does not know is labelled
/// (`unresolved-authors`).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum UnresolvedAuthors {
    /// The normalized email (`_invalid` for one outside RFC 5322 `atext`).
    #[default]
    Email,
    /// The one label `_unresolved`.
    Other,
    /// Not exported (still deduplicated against).
    Drop,
}

/// One `[vcs-activity-metrics.authors.<key>]` table, as written: an author
/// of the registry's configuration source, the highest precedence
/// (`specs/VCS-Activity-Metrics.md` § "The registry"). `<key>` is the
/// author's label: 1 to 64 characters of `[a-z0-9._-]`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct VcsActivityAuthorConfig {
    /// The author's name for display (`ah vcs-activity authors list`); never
    /// exported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The author's commit email addresses (matched trimmed and without
    /// regard to case, after the repository's .mailmap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emails: Option<Vec<String>>,
    /// The author's OpenPGP signing keys: a fingerprint (40 or 64 hex) or a
    /// 16-hex key id, with or without 0x and spaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openpgp_keys: Option<Vec<String>>,
    /// The author's SSH signing keys, as SHA256: fingerprints (what
    /// `ssh-keygen -l` prints).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_keys: Option<Vec<String>>,
    /// The author's forge accounts: "github:<numeric id>", "gitlab:<numeric
    /// id>" (gitlab.com) or "gitlab:<host>:<numeric id>".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge_accounts: Option<Vec<String>>,
}

/// One configured author after validation: its features normalized
/// ([`normalize_email`] and the others), each list sorted and without
/// duplicates.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfiguredAuthor {
    /// The author key (the `author` label).
    pub key: String,
    /// `display-name`, trimmed.
    pub display_name: Option<String>,
    /// `emails`, normalized.
    pub emails: Vec<String>,
    /// `openpgp-keys`, normalized.
    pub openpgp_keys: Vec<String>,
    /// `ssh-keys`, normalized.
    pub ssh_keys: Vec<String>,
    /// `forge-accounts`, normalized.
    pub forge_accounts: Vec<String>,
}

/// The longest author key.
pub const MAX_AUTHOR_KEY_LEN: usize = 64;

/// The longest `display-name`, in characters.
pub const MAX_DISPLAY_NAME_CHARS: usize = 128;

/// Whether `key` is an author key: 1 to [`MAX_AUTHOR_KEY_LEN`] characters of
/// `[a-z0-9._-]` (`specs/VCS-Activity-Metrics.md` § "Label value").
pub fn is_author_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_AUTHOR_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// An email as the registry compares it: trimmed and lowercased
/// (`specs/VCS-Activity-Metrics.md` § "Features", `email`).
pub fn normalize_email(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// An OpenPGP key as the registry compares it: uppercase hex with no `0x`,
/// spaces or trailing `!`, of 16 (a key id), 40 (a v4 fingerprint) or 64 (a
/// v6 fingerprint) digits; `None` for anything else (a short 8-hex id is
/// refused: it is too easily forged to name a person).
pub fn normalize_openpgp_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('!');
    let trimmed = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    let hex: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    (matches!(hex.len(), 16 | 40 | 64) && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_uppercase())
}

/// The 16-hex key id of a normalized OpenPGP key: a key id itself, the last
/// 16 digits of a v4 fingerprint, the first 16 of a v6 one
/// (<https://www.rfc-editor.org/rfc/rfc9580#section-5.5.4>). The registry
/// matches OpenPGP keys by it, so a signature that carries only an issuer
/// key id finds a registered fingerprint.
pub fn openpgp_key_id(normalized: &str) -> &str {
    match normalized.len() {
        40 => &normalized[24..],
        64 => &normalized[..16],
        _ => normalized,
    }
}

/// An SSH key fingerprint as the registry compares it: `SHA256:` and 43
/// unpadded base64 characters (the form `ssh-keygen -l` prints,
/// <https://man.openbsd.org/ssh-keygen>); `None` for anything else.
pub fn normalize_ssh_fingerprint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let digest = trimmed.strip_prefix("SHA256:")?.trim_end_matches('=');
    (digest.len() == 43
        && digest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/'))
    .then(|| format!("SHA256:{digest}"))
}

/// A forge account as the registry compares it: `github:<id>`,
/// `gitlab:<id>` (gitlab.com) or `gitlab:<host>:<id>`, the forge and host
/// lowercased, the id decimal digits; `None` for anything else.
pub fn normalize_forge_account(raw: &str) -> Option<String> {
    let lowered = raw.trim().to_lowercase();
    let digits =
        |id: &str| !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit());
    let host = |host: &str| {
        !host.is_empty()
            && host.len() <= 253
            && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    };
    match lowered.split(':').collect::<Vec<_>>().as_slice() {
        ["github", id] if digits(id) => Some(lowered.clone()),
        ["gitlab", id] if digits(id) => Some(lowered.clone()),
        ["gitlab", "gitlab.com", id] if digits(id) => Some(format!("gitlab:{id}")),
        ["gitlab", forge_host, id] if digits(id) && host(forge_host) => Some(lowered.clone()),
        _ => None,
    }
}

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
    /// The surfaces the series are exported to: "otlp", the daemon's OTLP
    /// exporter of [telemetry.otel] ("prometheus" is accepted once the
    /// daemon's Prometheus surface exists); default none, so nothing leaves
    /// the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<Vec<ExportSurface>>,
    /// How often every exported series is recorded again, unchanged, so a
    /// Prometheus backend keeps it fresh: at least 5s and below 5m (default
    /// 60s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_interval: Option<String>,
    /// The most per-author series exported (default 20000); past it whole
    /// (repository, author) pairs are dropped, least active first, and
    /// counted in ah_vcs_activity_series_dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_series: Option<u32>,
    /// The author label of an author no registry entry names: "email" (the
    /// normalized email, the default), "other" (the one label _unresolved)
    /// or "drop" (not exported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_authors: Option<UnresolvedAuthors>,
    /// Author labels exported, as globs (`*` matches any characters);
    /// default ["*"].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_authors: Option<Vec<String>>,
    /// Author labels never exported, as globs (default none); their changes
    /// are still deduplicated against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_authors: Option<Vec<String>>,
    /// The authors of the registry's configuration source, by author key
    /// (`[vcs-activity-metrics.authors.<key>]`): each with its display name,
    /// emails, OpenPGP and SSH signing keys and forge accounts. Configuration
    /// wins every conflict with the other sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<BTreeMap<String, VcsActivityAuthorConfig>>,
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
    /// `export`, without duplicates, in order.
    pub export: Option<Vec<ExportSurface>>,
    /// `refresh-interval`.
    pub refresh_interval: Option<Duration>,
    /// `max-series`.
    pub max_series: Option<u32>,
    /// `unresolved-authors`.
    pub unresolved_authors: Option<UnresolvedAuthors>,
    /// `include-authors`, no entry empty.
    pub include_authors: Option<Vec<String>>,
    /// `exclude-authors`, no entry empty.
    pub exclude_authors: Option<Vec<String>>,
    /// The `authors` tables, validated and normalized, by author key.
    pub authors: Option<Vec<ConfiguredAuthor>>,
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
        if self.export.is_some() {
            keys.push("vcs-activity-metrics.export");
        }
        if self.refresh_interval.is_some() {
            keys.push("vcs-activity-metrics.refresh-interval");
        }
        if self.max_series.is_some() {
            keys.push("vcs-activity-metrics.max-series");
        }
        if self.unresolved_authors.is_some() {
            keys.push("vcs-activity-metrics.unresolved-authors");
        }
        if self.include_authors.is_some() {
            keys.push("vcs-activity-metrics.include-authors");
        }
        if self.exclude_authors.is_some() {
            keys.push("vcs-activity-metrics.exclude-authors");
        }
        if self.authors.is_some() {
            keys.push(AUTHORS_KEY);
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
        if higher.export.is_some() {
            self.export = higher.export.clone();
        }
        if higher.refresh_interval.is_some() {
            self.refresh_interval = higher.refresh_interval.clone();
        }
        if higher.max_series.is_some() {
            self.max_series = higher.max_series;
        }
        if higher.unresolved_authors.is_some() {
            self.unresolved_authors = higher.unresolved_authors;
        }
        if higher.include_authors.is_some() {
            self.include_authors = higher.include_authors.clone();
        }
        if higher.exclude_authors.is_some() {
            self.exclude_authors = higher.exclude_authors.clone();
        }
        // Author by author: a higher layer's `[authors.<key>]` table replaces
        // the lower layer's table of the same key whole, and the other
        // authors of the lower layer stand.
        if let Some(higher_authors) = &higher.authors {
            let authors = self.authors.get_or_insert_with(BTreeMap::new);
            for (key, author) in higher_authors {
                authors.insert(key.clone(), author.clone());
            }
        }
    }

    /// Check the globs, the commit bound (1 to [`MAX_COMMITS_PER_PASS`]), the
    /// pass interval (at least [`MIN_PASS_INTERVAL`]), the refresh interval
    /// ([`MIN_REFRESH_INTERVAL`] to below [`LOOKBACK`]), the series bound
    /// (at least 1) and the export surfaces (`otlp` only, until the daemon's
    /// Prometheus surface exists).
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
        let refresh_interval = match &self.refresh_interval {
            None => None,
            Some(raw) => {
                let interval = parse_config_duration(raw)
                    .map_err(|error| key_error("refresh-interval", format!("{raw:?}: {error}")))?;
                if interval < MIN_REFRESH_INTERVAL || interval >= LOOKBACK {
                    return Err(key_error(
                        "refresh-interval",
                        format!(
                            "must be at least {}s and below {}s (a Prometheus backend's default \
                             lookback)",
                            MIN_REFRESH_INTERVAL.as_secs(),
                            LOOKBACK.as_secs()
                        ),
                    ));
                }
                Some(interval)
            }
        };
        if self.max_series == Some(0) {
            return Err(key_error("max-series", "must be at least 1"));
        }
        let export = match &self.export {
            None => None,
            Some(surfaces) => {
                let mut unique: Vec<ExportSurface> = Vec::new();
                for surface in surfaces {
                    if *surface == ExportSurface::Prometheus {
                        return Err(key_error(
                            "export",
                            "\"prometheus\" is not available yet: the daemon has no Prometheus \
                             surface (it arrives with the fleet observability metrics surface); \
                             use \"otlp\", or `ah vcs-activity show --format prometheus` for a \
                             node-exporter textfile",
                        ));
                    }
                    if !unique.contains(surface) {
                        unique.push(*surface);
                    }
                }
                Some(unique)
            }
        };
        Ok(VcsActivityMetricsSettings {
            enabled: self.enabled,
            include_repos,
            exclude_repos,
            max_commits_per_pass: self.max_commits_per_pass,
            min_pass_interval,
            export,
            refresh_interval,
            max_series: self.max_series,
            unresolved_authors: self.unresolved_authors,
            include_authors: globs("include-authors", self.include_authors.as_ref())?,
            exclude_authors: globs("exclude-authors", self.exclude_authors.as_ref())?,
            authors: match &self.authors {
                None => None,
                Some(authors) => Some(configured_authors(authors)?),
            },
        })
    }
}

/// The templated key every `[vcs-activity-metrics.authors.<key>]` value is
/// reported under ([`HostSection::set_keys`]; the policy floor's
/// `VcsActivityMetricsAuthors`).
pub const AUTHORS_KEY: &str = "vcs-activity-metrics.authors.*";

/// Validate and normalize the `authors` tables: every key an author key,
/// every display name short and printable, every feature well-formed, and
/// no feature named by two authors (a feature belongs to at most one author;
/// two OpenPGP keys with the same key id are the same feature).
fn configured_authors(
    authors: &BTreeMap<String, VcsActivityAuthorConfig>,
) -> Result<Vec<ConfiguredAuthor>, SectionKeyError> {
    let mut owners: BTreeMap<(&'static str, String), String> = BTreeMap::new();
    let mut configured = Vec::new();
    for (key, author) in authors {
        let field = |name: &str| format!("authors.{key}.{name}");
        if !is_author_key(key) {
            return Err(key_error(
                &format!("authors.{key}"),
                "an author key is 1 to 64 characters of a-z, 0-9, '.', '_' and '-'",
            ));
        }
        let display_name = match &author.display_name {
            None => None,
            Some(name) => {
                let name = name.trim();
                if name.is_empty()
                    || name.chars().count() > MAX_DISPLAY_NAME_CHARS
                    || name.chars().any(char::is_control)
                {
                    return Err(key_error(
                        &field("display-name"),
                        format!("must be 1 to {MAX_DISPLAY_NAME_CHARS} printable characters"),
                    ));
                }
                Some(name.to_string())
            }
        };
        let mut normalized = |name: &str,
                              kind: &'static str,
                              raw: Option<&Vec<String>>,
                              normalize: &dyn Fn(&str) -> Option<String>,
                              expected: &str|
         -> Result<Vec<String>, SectionKeyError> {
            let mut values = Vec::new();
            for value in raw.into_iter().flatten() {
                let Some(feature) = normalize(value) else {
                    return Err(key_error(
                        &field(name),
                        format!("{value:?} is not {expected}"),
                    ));
                };
                let identity = if kind == "openpgp_key" {
                    openpgp_key_id(&feature).to_string()
                } else {
                    feature.clone()
                };
                match owners.get(&(kind, identity.clone())) {
                    Some(owner) if owner != key => {
                        return Err(key_error(
                            &field(name),
                            format!("{value:?} is also a feature of author {owner:?}"),
                        ));
                    }
                    _ => {
                        owners.insert((kind, identity), key.clone());
                    }
                }
                if !values.contains(&feature) {
                    values.push(feature);
                }
            }
            values.sort();
            Ok(values)
        };
        let emails = normalized(
            "emails",
            "email",
            author.emails.as_ref(),
            &|raw| Some(normalize_email(raw)).filter(|email| !email.is_empty()),
            "an email address",
        )?;
        let openpgp_keys = normalized(
            "openpgp-keys",
            "openpgp_key",
            author.openpgp_keys.as_ref(),
            &normalize_openpgp_key,
            "an OpenPGP fingerprint (40 or 64 hex digits) or key id (16 hex digits)",
        )?;
        let ssh_keys = normalized(
            "ssh-keys",
            "ssh_key",
            author.ssh_keys.as_ref(),
            &normalize_ssh_fingerprint,
            "an SSH key fingerprint (SHA256: and 43 base64 characters)",
        )?;
        let forge_accounts = normalized(
            "forge-accounts",
            "forge_account",
            author.forge_accounts.as_ref(),
            &normalize_forge_account,
            "a forge account (github:<id>, gitlab:<id> or gitlab:<host>:<id>)",
        )?;
        configured.push(ConfiguredAuthor {
            key: key.clone(),
            display_name,
            emails,
            openpgp_keys,
            ssh_keys,
            forge_accounts,
        });
    }
    Ok(configured)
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
    fn the_vam_m2_keys_parse_and_are_checked() {
        let settings = section(
            "export = [\"otlp\", \"otlp\"]\nrefresh-interval = \"30s\"\nmax-series = 7\n\
             unresolved-authors = \"drop\"\ninclude-authors = [\"*@acme.io\"]\n\
             exclude-authors = [\"bot@*\"]",
        )
        .validate()
        .expect("valid");
        assert_eq!(settings.export, Some(vec![ExportSurface::Otlp]));
        assert_eq!(settings.refresh_interval, Some(Duration::from_secs(30)));
        assert_eq!(settings.max_series, Some(7));
        assert_eq!(settings.unresolved_authors, Some(UnresolvedAuthors::Drop));
        assert_eq!(
            settings.exclude_authors.as_deref(),
            Some(&["bot@*".to_string()][..])
        );
        for (text, key) in [
            ("export = [\"prometheus\"]", "vcs-activity-metrics.export"),
            (
                "refresh-interval = \"4s\"",
                "vcs-activity-metrics.refresh-interval",
            ),
            (
                "refresh-interval = \"5m\"",
                "vcs-activity-metrics.refresh-interval",
            ),
            ("max-series = 0", "vcs-activity-metrics.max-series"),
            (
                "exclude-authors = [\"\"]",
                "vcs-activity-metrics.exclude-authors",
            ),
        ] {
            let error = section(text).validate().expect_err(text);
            assert_eq!(error.key, key, "{text}");
        }
    }

    #[test]
    fn keys_of_later_milestones_and_misspellings_are_refused_when_parsed() {
        for text in [
            "forge-import = true",
            "[authors.zahary]\nemail = [\"z@x.io\"]",
            "[authors.zahary]\npgp-keys = [\"ABCDEF0123456789\"]",
            "export = [\"textfile\"]",
            "unresolved-authors = \"anonymous\"",
            "enable = true",
            "min-pass-interval = 300",
        ] {
            assert!(
                toml::from_str::<VcsActivityMetricsConfig>(text).is_err(),
                "{text} must be refused"
            );
        }
    }

    #[test]
    fn features_normalize_as_the_registry_compares_them() {
        assert_eq!(normalize_email("  Alice@Example.COM "), "alice@example.com");
        let fingerprint = "98495F57B1A58A5CEECCCA7379382D0B41C919BA";
        assert_eq!(
            normalize_openpgp_key("0x9849 5f57 b1a5 8a5c eecc  ca73 7938 2d0b 41c9 19ba")
                .as_deref(),
            Some(fingerprint)
        );
        assert_eq!(
            normalize_openpgp_key("79382d0b41c919ba!").as_deref(),
            Some("79382D0B41C919BA")
        );
        assert_eq!(openpgp_key_id(fingerprint), "79382D0B41C919BA");
        let v6 = "A".repeat(16) + &"B".repeat(48);
        assert_eq!(openpgp_key_id(&v6), "A".repeat(16));
        assert_eq!(normalize_openpgp_key("41C919BA"), None);
        assert_eq!(normalize_openpgp_key("Alice <alice@example.com>"), None);
        assert_eq!(
            normalize_ssh_fingerprint(" SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM ")
                .as_deref(),
            Some("SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM")
        );
        assert_eq!(normalize_ssh_fingerprint("MD5:aa:bb"), None);
        assert_eq!(normalize_ssh_fingerprint("SHA256:short"), None);
        assert_eq!(
            normalize_forge_account("GitHub:12345").as_deref(),
            Some("github:12345")
        );
        assert_eq!(
            normalize_forge_account("gitlab:gitlab.com:7").as_deref(),
            Some("gitlab:7")
        );
        assert_eq!(
            normalize_forge_account("gitlab:git.example.org:7").as_deref(),
            Some("gitlab:git.example.org:7")
        );
        assert_eq!(normalize_forge_account("github:zah"), None);
        assert_eq!(normalize_forge_account("bitbucket:7"), None);
        assert!(is_author_key("zahary.k-2_x"));
        assert!(!is_author_key("Zahary"));
        assert!(!is_author_key(""));
        assert!(!is_author_key(&"a".repeat(65)));
    }

    #[test]
    fn the_authors_tables_are_validated_and_normalized() {
        let settings = section(
            "[authors.zahary]\ndisplay-name = \" Zahary \"\n\
             emails = [\"Zahary@Example.com\", \"zahary@example.com\", \"12345+zah@users.noreply.github.com\"]\n\
             ssh-keys = [\"SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM\"]\n\
             openpgp-keys = [\"0x79382D0B41C919BA\"]\nforge-accounts = [\"GITHUB:12345\"]\n\
             [authors.bob]\nemails = [\"bob@example.com\"]",
        )
        .validate()
        .expect("valid");
        let authors = settings.authors.expect("authors");
        assert_eq!(authors.len(), 2);
        assert_eq!(authors[0].key, "bob");
        let zahary = &authors[1];
        assert_eq!(zahary.display_name.as_deref(), Some("Zahary"));
        assert_eq!(
            zahary.emails,
            vec![
                "12345+zah@users.noreply.github.com".to_string(),
                "zahary@example.com".to_string()
            ]
        );
        assert_eq!(zahary.openpgp_keys, vec!["79382D0B41C919BA".to_string()]);
        assert_eq!(zahary.forge_accounts, vec!["github:12345".to_string()]);
        for (text, key) in [
            (
                "[authors.Zahary]\nemails = [\"z@x.io\"]",
                "vcs-activity-metrics.authors.Zahary",
            ),
            (
                "[authors.z]\nssh-keys = [\"ssh-ed25519 AAAA\"]",
                "vcs-activity-metrics.authors.z.ssh-keys",
            ),
            (
                "[authors.z]\nopenpgp-keys = [\"41C919BA\"]",
                "vcs-activity-metrics.authors.z.openpgp-keys",
            ),
            (
                "[authors.z]\nforge-accounts = [\"github:zah\"]",
                "vcs-activity-metrics.authors.z.forge-accounts",
            ),
            (
                "[authors.z]\ndisplay-name = \"\"",
                "vcs-activity-metrics.authors.z.display-name",
            ),
            (
                "[authors.a]\nemails = [\"z@x.io\"]\n[authors.b]\nemails = [\" Z@X.io\"]",
                "vcs-activity-metrics.authors.b.emails",
            ),
            // One key, by fingerprint and by key id.
            (
                "[authors.a]\nopenpgp-keys = [\"98495F57B1A58A5CEECCCA7379382D0B41C919BA\"]\n\
                 [authors.b]\nopenpgp-keys = [\"79382D0B41C919BA\"]",
                "vcs-activity-metrics.authors.b.openpgp-keys",
            ),
        ] {
            let error = section(text).validate().expect_err(text);
            assert_eq!(error.key, key, "{text}");
        }
    }

    #[test]
    fn a_higher_layer_replaces_an_author_whole_and_keeps_the_others() {
        let mut lower = section(
            "[authors.a]\nemails = [\"a@x.io\", \"a2@x.io\"]\n[authors.b]\nemails = [\"b@x.io\"]",
        );
        lower.overlay(&section("[authors.a]\nemails = [\"a3@x.io\"]"));
        let authors = lower.validate().expect("valid").authors.expect("authors");
        assert_eq!(authors[0].emails, vec!["a3@x.io".to_string()]);
        assert_eq!(authors[1].emails, vec!["b@x.io".to_string()]);
        assert_eq!(lower.set_keys(), vec![AUTHORS_KEY]);
    }
}

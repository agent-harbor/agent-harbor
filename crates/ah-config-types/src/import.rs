// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[import]` configuration section: how `ah session import --upload`
//! imports this host's native agent sessions into a central server
//! (`specs/Fleet-Session-Archive.md` §3, `specs/Configuration.md`
//! § "`[import]` Section").
//!
//! ```toml
//! [import]
//! upload = true                     # false: this host never uploads
//! server = "hub"                    # [servers.<name>] or URL; default: the
//!                                   # default enrollment's server
//! exclude = ["~/scratch", "~/.claude/projects/*-private-*"]
//! concurrency = 2                   # sessions converted and uploaded at once
//! max-upload-bytes-per-second = 4194304   # 0: unlimited
//! low-priority = true               # idle IO class and lowered CPU priority
//! conversion-time-limit-secs = 600  # one session's conversion; 0: no limit
//! ```
//!
//! The command enforces these; this crate carries the values so the schema
//! validates them, and applies the defaults and bounds in one place.

use serde::{Deserialize, Serialize};

/// Default of [`ImportConfig::concurrency`].
pub const DEFAULT_CONCURRENCY: u32 = 2;

/// Upper bound of [`ImportConfig::concurrency`].
pub const MAX_CONCURRENCY: u32 = 16;

/// Default of [`ImportConfig::max_upload_bytes_per_second`]: 4 MiB/s, a small
/// share of a typical uplink, so a backfill does not starve the agents running
/// on the host.
pub const DEFAULT_MAX_UPLOAD_BYTES_PER_SECOND: u64 = 4 * 1024 * 1024;

/// Default of [`ImportConfig::conversion_time_limit_secs`]: ten minutes, far
/// above any real session's conversion (the largest take seconds) and short
/// enough that a stuck one costs a run little.
pub const DEFAULT_CONVERSION_TIME_LIMIT_SECS: u64 = 600;

/// The `[import]` configuration section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ImportConfig {
    /// Whether this host uploads its sessions; default `true`. `false` makes
    /// `ah session import --upload` upload nothing (a `--dry-run` still
    /// reports), so a periodic import installed fleet-wide can be turned off
    /// on one host.
    pub upload: Option<bool>,
    /// The server to import into, as `--server` takes it (a `[servers.<name>]`
    /// name or an http(s) URL); default: the default enrollment's server.
    pub server: Option<String>,
    /// Native session paths never imported: a path (and everything under it)
    /// or a glob pattern (`*`, `?`, `[...]`, `**`) matched against the whole
    /// path. A leading `~/` is the home directory.
    pub exclude: Option<Vec<String>>,
    /// Sessions converted and uploaded at once (1 to 16); default 2.
    pub concurrency: Option<u32>,
    /// The upload rate limit over all sessions, in bytes per second of
    /// recording frames; default 4 MiB/s; 0 is unlimited.
    pub max_upload_bytes_per_second: Option<u64>,
    /// Run at the idle IO priority and a lowered CPU priority where the
    /// platform has them; default `true`.
    pub low_priority: Option<bool>,
    /// The longest one session's conversion may take, in seconds; default
    /// 600; 0 is no limit. A session still converting then is reported
    /// unconvertible and retried by a later run.
    pub conversion_time_limit_secs: Option<u64>,
}

impl ImportConfig {
    /// Read `[import]` from a resolved configuration document.
    ///
    /// # Errors
    ///
    /// When the section is present but malformed (an unknown key, a wrong
    /// type, a concurrency out of range). A missing section is the default.
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        let config: Self = match resolved.get("import") {
            None | Some(serde_json::Value::Null) => return Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [import] section: {e}"))?,
        };
        if let Some(concurrency) = config.concurrency {
            if !(1..=MAX_CONCURRENCY).contains(&concurrency) {
                return Err(format!(
                    "invalid [import] section: concurrency must be 1 to {MAX_CONCURRENCY}, got \
                     {concurrency}"
                ));
            }
        }
        Ok(config)
    }

    /// Whether this host uploads (default `true`).
    pub fn upload_enabled(&self) -> bool {
        self.upload.unwrap_or(true)
    }

    /// The effective concurrency.
    pub fn concurrency(&self) -> u32 {
        self.concurrency.unwrap_or(DEFAULT_CONCURRENCY)
    }

    /// The effective rate limit; `None` is unlimited.
    pub fn max_upload_bytes_per_second(&self) -> Option<u64> {
        match self.max_upload_bytes_per_second.unwrap_or(DEFAULT_MAX_UPLOAD_BYTES_PER_SECOND) {
            0 => None,
            rate => Some(rate),
        }
    }

    /// Whether to lower the process's IO and CPU priority (default `true`).
    pub fn low_priority(&self) -> bool {
        self.low_priority.unwrap_or(true)
    }

    /// The effective conversion time limit; `None` is no limit.
    pub fn conversion_time_limit(&self) -> Option<std::time::Duration> {
        match self.conversion_time_limit_secs.unwrap_or(DEFAULT_CONVERSION_TIME_LIMIT_SECS) {
            0 => None,
            seconds => Some(std::time::Duration::from_secs(seconds)),
        }
    }

    /// The exclusion patterns.
    pub fn exclude(&self) -> &[String] {
        self.exclude.as_deref().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_missing_section_is_the_default() {
        let config = ImportConfig::from_resolved(&json!({})).unwrap();
        assert!(config.upload_enabled());
        assert_eq!(config.concurrency(), DEFAULT_CONCURRENCY);
        assert_eq!(
            config.max_upload_bytes_per_second(),
            Some(DEFAULT_MAX_UPLOAD_BYTES_PER_SECOND)
        );
        assert!(config.low_priority());
        assert_eq!(
            config.conversion_time_limit(),
            Some(std::time::Duration::from_secs(
                DEFAULT_CONVERSION_TIME_LIMIT_SECS
            ))
        );
        assert!(config.exclude().is_empty());
        assert_eq!(config.server, None);
    }

    #[test]
    fn every_key_parses_and_zero_is_unlimited() {
        let config = ImportConfig::from_resolved(&json!({"import": {
            "upload": false,
            "server": "hub",
            "exclude": ["~/scratch", "/srv/*/private"],
            "concurrency": 4,
            "max-upload-bytes-per-second": 0,
            "low-priority": false,
            "conversion-time-limit-secs": 0,
        }}))
        .unwrap();
        assert!(!config.upload_enabled());
        assert_eq!(config.server.as_deref(), Some("hub"));
        assert_eq!(config.exclude(), ["~/scratch", "/srv/*/private"]);
        assert_eq!(config.concurrency(), 4);
        assert_eq!(config.max_upload_bytes_per_second(), None);
        assert!(!config.low_priority());
        assert_eq!(config.conversion_time_limit(), None);
    }

    #[test]
    fn unknown_keys_and_out_of_range_concurrency_are_refused() {
        assert!(ImportConfig::from_resolved(&json!({"import": {"uplod": true}})).is_err());
        assert!(ImportConfig::from_resolved(&json!({"import": {"concurrency": 0}})).is_err());
        assert!(ImportConfig::from_resolved(&json!({"import": {"concurrency": 17}})).is_err());
        assert!(ImportConfig::from_resolved(&json!({"import": {"exclude": "~/x"}})).is_err());
    }
}

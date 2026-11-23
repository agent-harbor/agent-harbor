// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **How the fetcher runs**: the typed form of the `[repository-fetcher]`
//! section (`specs/Configuration.md` § "[repository-fetcher] Section";
//! `specs/Repository-State-Fetcher.md` § "Configuration").
//!
//! RSF-M1 stage 2 runs the fetcher with these defaults; stage 4 reads the
//! configuration keys into the same struct (user and system scopes only) and
//! the server's TOML section into it, so nothing here parses configuration.
//! The defaults are the operator's decision of 2026-11-19: background
//! fetching **on**, every **5 minutes** for active remotes and **hourly** for
//! dormant ones on a user's machine; a server keeps the workspace feed's one
//! minute.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::fetcher::FetcherSettings;
use crate::mirror::{DaemonMirrors, MirrorFilter, MirrorLocation};
use crate::reprobuild::{ReprobuildClones, resolve_clones_root};

/// `mirror-location`: where remotes are fetched to
/// (`specs/Repository-State-Fetcher.md` § "Where it fetches").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MirrorLocationChoice {
    /// `daemon`: daemon-owned bare mirrors (the default).
    #[default]
    Daemon,
    /// `reprobuild-clones`: the remote's existing Reprobuild clone cache,
    /// with a daemon-owned mirror for every remote that has none. `root` is
    /// `reprobuild-clones-root`; unset, it is resolved in Reprobuild's order
    /// from the daemon's environment ([`resolve_clones_root`]). Only a
    /// single-tenant daemon or server, running as the user who owns the
    /// pools, may use it.
    ReprobuildClones {
        /// `reprobuild-clones-root`.
        root: Option<PathBuf>,
    },
}

/// The `[repository-fetcher]` settings, plus the scheduler's internal
/// cadences (which are not configuration keys).
#[derive(Debug, Clone, PartialEq)]
pub struct FetcherConfig {
    /// `enabled`: background fetching. Off: no scheduler, no rounds.
    pub enabled: bool,
    /// `interval`: the round interval of an active remote.
    pub interval: Duration,
    /// `dormant-interval`: the round interval of a dormant remote.
    pub dormant_interval: Duration,
    /// `active-window`: how recently a checkout must have been used for its
    /// remotes to be active.
    pub active_window: Duration,
    /// `max-concurrent`: rounds at once.
    pub max_concurrent: usize,
    /// `max-per-host`: rounds at once against one host.
    pub max_per_host: usize,
    /// `probe-timeout`: a probe (and every local Git command of a round) is
    /// killed with its process group after this; also the longest wait for a
    /// mirror's lock.
    pub probe_timeout: Duration,
    /// `fetch-timeout`: a fetch is killed with its process group after this.
    pub fetch_timeout: Duration,
    /// `max-backoff`: the longest wait after failures.
    pub max_backoff: Duration,
    /// `filter`: the partial-clone filter of daemon-owned mirrors.
    pub filter: MirrorFilter,
    /// `mirror-location` (and `reprobuild-clones-root`).
    pub mirror_location: MirrorLocationChoice,
    /// `exclude`: globs over remotes' canonical forms and local paths that
    /// are never fetched ([`crate::set::Exclusions`]).
    pub exclude: Vec<String>,
    /// `mirror-retention`: a mirror whose remote has been out of the set
    /// this long is deleted, with its model.
    pub mirror_retention: Duration,
    /// How often the scheduler wakes to start the rounds that are due
    /// (§ "Scheduling": every 10 s). Not a configuration key.
    pub pass_interval: Duration,
    /// How often the repository set is recomputed (§ "Which repositories"):
    /// at the first pass after this long, and at once after a registration.
    /// Not a configuration key.
    pub set_refresh: Duration,
    /// A remote is nudged at most once per this long (§ "Nudges": 30 s). Not
    /// a configuration key.
    pub nudge_spacing: Duration,
    /// Run rounds at reduced CPU and I/O priority (§ "Priority"). Not a
    /// configuration key; tests of priority-independent behaviour may turn
    /// it off.
    pub low_priority: bool,
}

impl FetcherConfig {
    /// A user's machine (the daemon): on, 5 minutes active, hourly dormant,
    /// blob-less mirrors.
    pub fn daemon() -> Self {
        Self {
            enabled: true,
            interval: Duration::from_secs(5 * 60),
            dormant_interval: Duration::from_secs(60 * 60),
            active_window: Duration::from_secs(7 * 24 * 60 * 60),
            max_concurrent: 4,
            max_per_host: 2,
            probe_timeout: Duration::from_secs(60),
            fetch_timeout: Duration::from_secs(10 * 60),
            max_backoff: Duration::from_secs(60 * 60),
            filter: MirrorFilter::BlobNone,
            mirror_location: MirrorLocationChoice::Daemon,
            exclude: Vec::new(),
            mirror_retention: Duration::from_secs(30 * 24 * 60 * 60),
            pass_interval: Duration::from_secs(10),
            set_refresh: Duration::from_secs(60),
            nudge_spacing: Duration::from_secs(30),
            low_priority: true,
        }
    }

    /// A server: the daemon's settings with the workspace feed's one-minute
    /// interval and full mirrors.
    pub fn server() -> Self {
        Self {
            interval: Duration::from_secs(60),
            filter: MirrorFilter::None,
            ..Self::daemon()
        }
    }

    /// The mirror location `mirror_location` names, with daemon-owned mirrors
    /// under `root` (`<state dir>/repository-fetcher`). An unset clones root
    /// is resolved from `environment` (the daemon's start-up environment;
    /// `None` reads the process's own). Fails when the clones root cannot be
    /// resolved or the fetcher id cannot be kept.
    pub fn mirror_location(
        &self,
        root: &Path,
        environment: Option<&[(OsString, OsString)]>,
    ) -> anyhow::Result<Arc<dyn MirrorLocation>> {
        let daemon = DaemonMirrors::new(root, self.filter);
        match &self.mirror_location {
            MirrorLocationChoice::Daemon => Ok(Arc::new(daemon)),
            MirrorLocationChoice::ReprobuildClones { root: clones } => {
                let clones = match clones {
                    Some(clones) => clones.clone(),
                    None => resolve_clones_root(
                        |name| match environment {
                            Some(environment) => environment
                                .iter()
                                .find(|(key, _)| key.as_os_str() == std::ffi::OsStr::new(name))
                                .map(|(_, value)| value.clone()),
                            None => std::env::var_os(name),
                        },
                        cfg!(windows),
                    )
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "no Reprobuild clones root: set reprobuild-clones-root, or start the \
                             daemon with HOME, XDG_CACHE_HOME or REPRO_WORKSPACE_CLONES set"
                        )
                    })?,
                };
                Ok(Arc::new(ReprobuildClones::new(clones, daemon)?))
            }
        }
    }

    /// The settings each round runs with, making anonymous homes (multi-tenant
    /// rounds) under `scratch_root`.
    pub fn round_settings(&self, scratch_root: impl Into<PathBuf>) -> FetcherSettings {
        FetcherSettings {
            interval: self.interval,
            dormant_interval: self.dormant_interval,
            max_backoff: self.max_backoff,
            probe_timeout: self.probe_timeout,
            fetch_timeout: self.fetch_timeout,
            low_priority: self.low_priority,
            ..FetcherSettings::daemon(scratch_root)
        }
    }
}

impl Default for FetcherConfig {
    fn default() -> Self {
        Self::daemon()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_operators_decision() {
        let daemon = FetcherConfig::default();
        assert!(daemon.enabled);
        assert_eq!(daemon.interval, Duration::from_secs(300));
        assert_eq!(daemon.dormant_interval, Duration::from_secs(3600));
        assert_eq!(daemon.filter, MirrorFilter::BlobNone);
        let server = FetcherConfig::server();
        assert_eq!(server.interval, Duration::from_secs(60));
        assert_eq!(server.dormant_interval, Duration::from_secs(3600));
        assert_eq!(server.filter, MirrorFilter::None);
        let settings = daemon.round_settings("/scratch");
        assert_eq!(settings.dormant_interval, Duration::from_secs(3600));
        assert!(settings.low_priority);
    }
}

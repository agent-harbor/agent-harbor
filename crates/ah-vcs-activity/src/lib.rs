// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **VCS activity metrics** (`specs/VCS-Activity-Metrics.md`; milestones
//! VAM-M1, VAM-M2, VAM-M3 and VAM-M4): for every author, per repository, the number of commits and the
//! lines added, removed and edited per file type, over rolling 7, 30 and 90
//! day windows of authored dates, counted from the repository state
//! fetcher's mirrors.
//!
//! * [`engine`] runs a **pass**: it walks the counted remotes' branch tips
//!   in the fetcher's mirrors through `MirrorReader` (it runs no network Git
//!   of its own), reads each new commit once into the commit cache
//!   (`ah_local_db::VcsActivityStore`) and recomputes the report.
//! * [`count`] holds the counting rules: families of remotes sharing a root
//!   commit, changes deduplicated by the badges' blinded patch id and
//!   message-digest rule
//!   (`ah_domain_types::telemetry_badge::message_duplicate_groups`) with the
//!   author date as the timestamp, the representative of each change and the
//!   remote it is counted under.
//! * [`hunks`] turns a zero-context patch into lines added, removed and
//!   edited (`edited = min(removed, added)` per hunk).
//! * [`file_types`] is the versioned file-type map with its `vendored`,
//!   `generated` and `lockfile` classes.
//! * [`mailmap`] applies the repository's `.mailmap` to author emails.
//! * [`identity`] reads a commit's identifying features: forge accounts of
//!   no-reply addresses and the key of its OpenPGP or SSH signature, parsed
//!   from the commit object and never verified (no `gpg`, no `ssh-keygen`).
//! * [`authors`] is the registry's CLI source: what `ah vcs-activity authors
//!   add|link|unlink` store, checked against the higher sources.
//! * [`registry`] is the author registry: its configuration, self, CLI and
//!   forge sources in precedence order, and the resolution of a
//!   commit's features (`ssh_key`, `openpgp_key`, `forge_account`, `email`)
//!   to one author key, with conflicts counted.
//! * [`forge`] is the registry's forge source (VAM-M4): off unless
//!   `forge-import = true`, it asks GitHub and GitLab for the accounts of
//!   unknown emails, the public signing keys of known accounts and the
//!   user's own verified emails, bounded per run and by the forges'
//!   rate-limit headers. It is the one part of this crate that calls a
//!   network API.
//! * [`report`] holds the series, bounds them by `max-series` (whole pairs,
//!   least active first) and renders them as text, JSON and the Prometheus
//!   exposition format (`ah vcs-activity show`).
//! * [`export`] records a report's series as OTLP gauges through the
//!   daemon's host exporter, re-recorded every `refresh-interval`.
//!
//! Counting and export are both off by default (decided 2026-11-26, spec
//! Q10): nothing leaves the machine unless `export = ["otlp"]` is set in a
//! host file. Nothing here writes a badge table or any public surface
//! (VAM-AREQ7).

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod authors;
pub mod count;
pub mod engine;
pub mod export;
pub mod file_types;
pub mod forge;
pub mod hunks;
pub mod identity;
pub mod mailmap;
pub mod registry;
pub mod report;

pub use count::UnresolvedAuthor;
pub use engine::{
    DEFAULT_MAX_SERIES, DEFAULT_REFRESH_INTERVAL, Engine, EngineSettings, READ_BATCH,
};
pub use export::{OtlpRecorder, RecordSummary};
pub use file_types::FILE_TYPE_MAP_VERSION;
pub use forge::{ForgeImportSettings, ForgeImporter, ForgeKind, ImportSummary, StopReason};
pub use identity::FeatureKind;
pub use registry::{Registry, SelfIdentity, Source};
pub use report::{COUNTING_RULES_VERSION, ChangeKind, GroupBy, Report, Series};

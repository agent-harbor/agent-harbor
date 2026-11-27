// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **VCS activity metrics** (`specs/VCS-Activity-Metrics.md`; milestones
//! VAM-M1 and VAM-M2): for every author, per repository, the number of commits and the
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

pub mod count;
pub mod engine;
pub mod export;
pub mod file_types;
pub mod hunks;
pub mod mailmap;
pub mod report;

pub use engine::{
    DEFAULT_MAX_SERIES, DEFAULT_REFRESH_INTERVAL, Engine, EngineSettings, READ_BATCH,
};
pub use export::{OtlpRecorder, RecordSummary};
pub use file_types::FILE_TYPE_MAP_VERSION;
pub use report::{COUNTING_RULES_VERSION, ChangeKind, GroupBy, Report, Series};

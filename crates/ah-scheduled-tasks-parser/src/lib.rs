// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Schedule-spec parser + next-fire computation for the Scheduled
//! Tasks subsystem (Phase S.3 of `specs/Scheduled-Tasks.md`).
//!
//! Used by:
//! - S.4 scheduler runtime to compute `next_fire_at`.
//! - S.3 REST `validate-schedule` + `/next-fires` endpoints.
//!
//! # Design
//!
//! Each trigger variant gets its own module
//! ([`cron_expr`] / [`interval`] / [`rrule`]) wrapping a third-party
//! parser with the narrowing rules from the spec.  The top-level
//! [`next_fire`] / [`preview_fires`] functions dispatch on
//! [`ah_domain_types::scheduled_task::ScheduleTrigger`] and convert
//! between the configured IANA timezone and UTC. A scheduled task's own
//! fires — anchored at its creation and jittered per task — come from
//! [`next_fire_for_task`] / [`scheduled_next_fire_at`], which every
//! `next_fire_at` write uses.
//!
//! # Crate-dep choices (see milestone S.3 §Deliverables)
//!
//! - `cron = "0.16"` — the POSIX cron parser does NOT accept 5-field
//!   expressions natively, so this module normalises 5-field input to
//!   the 6-field form the crate expects (prepending `"0 "` for
//!   seconds).  Aliases (`@daily`, ...) pass through.
//! - `rrule = "0.14"` — the RFC 5545 parser.  Component-level
//!   rejection (`BYSECOND`) is implemented by a pre-scan because the
//!   crate accepts it directly.
//! - `iso8601-duration = "0.2"` — ISO 8601 duration parser.  Variable-
//!   length units (`P1M`, `P1Y`) are rejected post-parse.
//! - `chrono-tz = "0.10"` — IANA timezone database (bumped from `0.9`
//!   so `rrule` shares the same major).

pub mod cron_expr;
pub mod error;
pub mod interval;
pub mod jitter;
pub mod natural;
pub mod next_fire;
pub mod rrule;

pub use error::{ParseError, ScheduleError};
pub use jitter::apply_jitter;
pub use natural::parse_natural;
pub use next_fire::{
    DEFAULT_JITTER_CAP_SECS, FireOwner, MAX_AT_HORIZON_DAYS, base_next_fire, check_jitter,
    check_one_shot, next_fire, next_fire_for_owner, next_fire_for_task, preview_fires,
    preview_fires_for_task, preview_fires_for_task_until, preview_fires_until,
    preview_fires_until_cap, scheduled_next_fire_at,
};

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The breakage report contract (`specs/Breakage-Ingestion-API.md`).
//!
//! Agent Harbor installations that have opted in send **breakage reports**:
//! small, closed-schema records that say which provider integration broke and
//! how, and never carry a payload, a secret or a personal identifier. This
//! crate is the contract both sides share:
//!
//! - [`schema`]: the closed v1 types ([`BreakageReportV1`] and its parts);
//! - [`registry`]: the closed vocabulary of subsystems, providers, collection
//!   paths, surfaces and variants;
//! - [`field_path`]: the structural field path grammar;
//! - [`detectors`]: DS1-DS8, which catch data that fits the grammar but is
//!   not a field name;
//! - [`validate_report`]: the allow-list validator the client runs before
//!   sending and the ingest service runs as enforcement. It refuses a report
//!   whole and returns a [`Rejection`] that never holds the refused value;
//! - [`path`]: [`FieldPath`], the field path builder with client-side
//!   collapsing (no constructor from a string);
//! - [`builder`]: [`BreakageEvent`] and its builder, which runs the
//!   validator so an event that exists always yields valid reports;
//! - [`fingerprint`]: [`shape_fingerprint`] and [`group_key`], derived only
//!   from validated values, as the service derives them;
//! - [`aggregate`]: [`HourlyAggregator`], the bounded hourly aggregation with
//!   an injected [`Clock`].
//!
//! The default feature set is pure: no I/O and no network. The `client`
//! feature adds [`client`] (milestone BI5): the consent gate, the outbox, the
//! sender, the installation credential and the local log. It is the only
//! module that does I/O, and the only one behind a feature.

pub mod aggregate;
pub mod builder;
#[cfg(feature = "client")]
pub mod client;
pub mod detectors;
pub mod field_path;
pub mod fingerprint;
pub mod path;
pub mod registry;
pub mod schema;
mod validate;

pub use aggregate::{
    AggregatorStats, ClientError, Clock, HourlyAggregator, MAX_KEYS_PER_HOUR, MAX_UNSENT_REPORTS,
    RecordOutcome, ReportingClient, SystemClock, WINDOW_SECONDS, format_window_start, hour_start,
    round_occurrences,
};
pub use builder::{BreakageEvent, BreakageEventBuilder, BuildError, ExpectedField, FieldChange};
pub use fingerprint::{
    GroupKey, SHAPE_FINGERPRINT_HEX_LEN, SHAPE_FINGERPRINT_PREFIX, event_group_key,
    event_shape_fingerprint, group_key, shape_fingerprint,
};
pub use path::FieldPath;

pub use schema::{
    ALLOWED_OCCURRENCES, BreakageReportV1, ChangedField, ClientInfo, Component, ErrorClass,
    Expected, MAX_CHANGED_FIELDS, MAX_FIELD_PATH_BYTES, MAX_FIELD_PATH_SEGMENTS, MAX_REPORT_BYTES,
    Observed, OsFamily, SCHEMA_VERSION,
};
pub use validate::{
    MAX_VERSION_BYTES, MAX_WINDOW_START_AHEAD_SECONDS, MAX_WINDOW_START_BEHIND_SECONDS, Rejection,
    RejectionReason, ValidatedReport, is_release_version, parse_window_start, validate_report,
    validate_report_at,
};

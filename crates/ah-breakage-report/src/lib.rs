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
//!   whole and returns a [`Rejection`] that never holds the refused value.
//!
//! The default feature set is pure: no I/O and no network. The `client`
//! feature (the consent gate, outbox and sender) is filled by a later
//! milestone (BI5); the builder, fingerprint and aggregation are BI1b.

pub mod detectors;
pub mod field_path;
pub mod registry;
pub mod schema;
mod validate;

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

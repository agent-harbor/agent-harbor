// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Breakage events and their builder (`specs/Breakage-Ingestion-API.md`
//! § Client, § Builder).
//!
//! A [`BreakageEvent`] is the typed, pre-aggregation form of a report: the
//! report fields without `window_start`, `occurrences` and `client` (but
//! with the optional `component_version`, which describes the parsed program
//! rather than the reporting process). It is built from parser-side
//! knowledge only:
//!
//! ```
//! use ah_breakage_report::{
//!     BreakageEvent, ChangedField, ErrorClass, Expected, FieldPath, Observed,
//! };
//!
//! let event = BreakageEvent::builder(
//!     "account-limits",
//!     "anthropic",
//!     "provider_api",
//!     "anthropic.oauth_usage",
//! )
//! .variant("v1")
//! .error_class(ErrorClass::TypeMismatch)
//! .changed_field(
//!     ChangedField::expected(
//!         FieldPath::root().push_key("five_hour").push_key("utilization"),
//!         Expected::Number,
//!     )
//!     .observed(Observed::String),
//! )
//! .build()
//! .expect("a registered surface and a consistent error class");
//! assert_eq!(event.changed_fields()[0].path, "five_hour.utilization");
//! ```
//!
//! Nothing here accepts a body, a header value, a DOM node or a path string:
//! a changed field's path is a [`FieldPath`], which has no constructor from an
//! arbitrary string. [`BreakageEventBuilder::build`] then runs the real
//! validator ([`crate::validate_report_at`]) over a probe report made of the
//! event and fixed, valid envelope values, so an event that exists is one
//! every report aggregated from it passes the validator with (the envelope
//! is controlled by the aggregator: a grammar-checked client, an hour
//! formatted by this crate, a power of ten).

use crate::path::FieldPath;
use crate::registry::UNKNOWN_VARIANT;
use crate::schema::{
    BreakageReportV1, ChangedField, ClientInfo, Component, ErrorClass, Expected,
    MAX_CHANGED_FIELDS, Observed, OsFamily, SCHEMA_VERSION,
};
use crate::validate::{Rejection, is_release_version, validate_report_at};

/// The collection path whose reports may carry `client.component_version`.
const AGENT_OUTPUT: &str = "agent_output";

/// The probe report's envelope: valid values that the validator accepts, so
/// a probe refusal is always about the event's own fields.
const PROBE_APP_VERSION: &str = "0.0.0";
const PROBE_WINDOW_START: &str = "1970-01-01T00:00:00Z";
const PROBE_NOW_UNIX: i64 = 0;

/// Why an event could not be built. None of the variants holds input data;
/// [`Rejection`] holds only a reason code and a JSON pointer into the probe
/// report.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    /// [`BreakageEventBuilder::error_class`] was never called.
    #[error("breakage event has no error class")]
    MissingErrorClass,
    /// A changed field's path is the document root (no segment pushed), which
    /// names no member.
    #[error("breakage event changed field {index} has an empty path")]
    RootPath {
        /// The changed field's position in the order it was added.
        index: usize,
    },
    /// The validator refused the event: an unregistered
    /// `(subsystem, provider, collection_path, surface, variant)` tuple,
    /// changed fields that disagree with the error class, a path shape the
    /// collection path does not accept, …
    #[error("breakage event refused: {0}")]
    Refused(Rejection),
    /// The probe report could not be serialized (not expected to happen: the
    /// types serialize infallibly).
    #[error("breakage event could not be encoded")]
    Encoding,
}

/// A changed field whose path and expectation are known, before what was
/// observed is: the first half of
/// `ChangedField::expected(path, Expected::Number).observed(Observed::String)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedField {
    path: FieldPath,
    expected: Expected,
}

impl ExpectedField {
    /// What the parser found at the expected location.
    pub fn observed(self, observed: Observed) -> FieldChange {
        FieldChange {
            path: self.path,
            expected: self.expected,
            observed,
        }
    }
}

/// A changed field as a parser describes it, with a [`FieldPath`] (never a
/// string) as its path. [`BreakageEventBuilder::changed_field`] turns it into
/// the report's [`ChangedField`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldChange {
    path: FieldPath,
    expected: Expected,
    observed: Observed,
}

impl FieldChange {
    /// The path.
    pub fn path(&self) -> &FieldPath {
        &self.path
    }

    /// What the parser expected.
    pub fn expected(&self) -> Expected {
        self.expected
    }

    /// What it found.
    pub fn observed(&self) -> Observed {
        self.observed
    }
}

impl ChangedField {
    /// Start a changed field at `path`, where the parser expected `expected`.
    /// Finish it with [`ExpectedField::observed`].
    pub fn expected(path: FieldPath, expected: Expected) -> ExpectedField {
        ExpectedField { path, expected }
    }
}

/// One breakage observed by a subsystem on this device, before aggregation.
///
/// Its fields are private and it is created only by
/// [`BreakageEventBuilder::build`], which has validated them: the changed
/// fields are sorted by path without duplicates, and every report built from
/// the event with a valid envelope passes [`crate::validate_report_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakageEvent {
    subsystem: String,
    provider: String,
    collection_path: String,
    surface: String,
    variant: String,
    error_class: ErrorClass,
    changed_fields: Vec<ChangedField>,
    component_version: Option<String>,
    changed_fields_truncated: bool,
}

impl BreakageEvent {
    /// Start an event for a surface of a subsystem, read by `provider`
    /// through `collection_path`. All four are registry ids
    /// ([`crate::registry`]); [`BreakageEventBuilder::build`] refuses a tuple
    /// the registry does not hold.
    pub fn builder(
        subsystem: &str,
        provider: &str,
        collection_path: &str,
        surface: &str,
    ) -> BreakageEventBuilder {
        BreakageEventBuilder {
            subsystem: subsystem.to_string(),
            provider: provider.to_string(),
            collection_path: collection_path.to_string(),
            surface: surface.to_string(),
            variant: UNKNOWN_VARIANT.to_string(),
            error_class: None,
            changed_fields: Vec::new(),
            component_version: None,
        }
    }

    /// The subsystem id.
    pub fn subsystem(&self) -> &str {
        &self.subsystem
    }

    /// The provider id.
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// The collection path.
    pub fn collection_path(&self) -> &str {
        &self.collection_path
    }

    /// The surface id.
    pub fn surface(&self) -> &str {
        &self.surface
    }

    /// The variant (`unknown` unless the builder was given one).
    pub fn variant(&self) -> &str {
        &self.variant
    }

    /// What broke.
    pub fn error_class(&self) -> ErrorClass {
        self.error_class
    }

    /// The changed fields, sorted by path, without duplicate paths.
    pub fn changed_fields(&self) -> &[ChangedField] {
        &self.changed_fields
    }

    /// The parsed program's version (`agent_output` only).
    pub fn component_version(&self) -> Option<&str> {
        self.component_version.as_deref()
    }

    /// Whether more than [`MAX_CHANGED_FIELDS`] distinct paths were given,
    /// so that only the first 16 in path order were kept.
    pub fn changed_fields_truncated(&self) -> bool {
        self.changed_fields_truncated
    }

    /// The report for this event with the given envelope. The caller (the
    /// aggregator) supplies a grammar-checked `app_version`, a formatted
    /// hour and an allowed `occurrences`, and validates the result.
    pub(crate) fn to_report(
        &self,
        app_version: &str,
        component: Component,
        os_family: OsFamily,
        window_start: &str,
        occurrences: u32,
    ) -> BreakageReportV1 {
        BreakageReportV1 {
            schema_version: SCHEMA_VERSION,
            subsystem: self.subsystem.clone(),
            provider: self.provider.clone(),
            collection_path: self.collection_path.clone(),
            surface: self.surface.clone(),
            variant: self.variant.clone(),
            error_class: self.error_class,
            changed_fields: self.changed_fields.clone(),
            client: ClientInfo {
                app_version: app_version.to_string(),
                component,
                os_family,
                component_version: self.component_version.clone(),
            },
            window_start: window_start.to_string(),
            occurrences,
        }
    }
}

/// The builder of a [`BreakageEvent`]; see [`BreakageEvent::builder`].
#[derive(Debug, Clone)]
#[must_use]
pub struct BreakageEventBuilder {
    subsystem: String,
    provider: String,
    collection_path: String,
    surface: String,
    variant: String,
    error_class: Option<ErrorClass>,
    changed_fields: Vec<FieldChange>,
    component_version: Option<String>,
}

impl BreakageEventBuilder {
    /// The known variant of the surface the parser selected. Defaults to
    /// `unknown` (no known variant matched).
    pub fn variant(mut self, variant: &str) -> Self {
        self.variant = variant.to_string();
        self
    }

    /// What broke.
    pub fn error_class(mut self, error_class: ErrorClass) -> Self {
        self.error_class = Some(error_class);
        self
    }

    /// Add one changed field. Required (at least one) for the field classes
    /// ([`ErrorClass::requires_changed_fields`]) and refused for the others.
    pub fn changed_field(mut self, field: FieldChange) -> Self {
        self.changed_fields.push(field);
        self
    }

    /// The version of the external program whose output was parsed, for
    /// `agent_output` events. Omitted (spec § Fields) when the version does
    /// not fit the release version grammar or the event is on another
    /// collection path, rather than refusing the event.
    pub fn component_version(mut self, version: &str) -> Self {
        self.component_version = Some(version.to_string());
        self
    }

    /// Build and validate the event.
    ///
    /// Changed fields are sorted by path (byte order) and, where collapsing
    /// made two paths equal, merged: the entry first in
    /// `(path, expected, observed)` wire-spelling order is kept, so the result
    /// does not depend on the order fields were added. At most
    /// [`MAX_CHANGED_FIELDS`] are kept, the first in path order.
    pub fn build(self) -> Result<BreakageEvent, BuildError> {
        let error_class = self.error_class.ok_or(BuildError::MissingErrorClass)?;
        if let Some(index) = self.changed_fields.iter().position(|field| field.path.is_root()) {
            return Err(BuildError::RootPath { index });
        }

        let mut fields: Vec<ChangedField> = self
            .changed_fields
            .into_iter()
            .map(|field| ChangedField {
                path: field.path.as_string(),
                expected: field.expected,
                observed: field.observed,
            })
            .collect();
        fields.sort_by(|a, b| {
            (a.path.as_str(), a.expected.as_str(), a.observed.as_str()).cmp(&(
                b.path.as_str(),
                b.expected.as_str(),
                b.observed.as_str(),
            ))
        });
        fields.dedup_by(|later, earlier| later.path == earlier.path);
        let changed_fields_truncated = fields.len() > MAX_CHANGED_FIELDS;
        fields.truncate(MAX_CHANGED_FIELDS);

        let component_version = self
            .component_version
            .filter(|version| self.collection_path == AGENT_OUTPUT && is_release_version(version));

        let event = BreakageEvent {
            subsystem: self.subsystem,
            provider: self.provider,
            collection_path: self.collection_path,
            surface: self.surface,
            variant: self.variant,
            error_class,
            changed_fields: fields,
            component_version,
            changed_fields_truncated,
        };

        // The probe: the event in a report with a valid envelope, through the
        // real validator. Every rule that concerns the event's own fields
        // (registry tuple, error class consistency, collection-path path
        // shapes, grammars, detectors) is decided here, by the same code the
        // service runs.
        let probe = event.to_report(
            PROBE_APP_VERSION,
            Component::Daemon,
            OsFamily::Other,
            PROBE_WINDOW_START,
            1,
        );
        let bytes = serde_json::to_vec(&probe).map_err(|_| BuildError::Encoding)?;
        validate_report_at(&bytes, PROBE_NOW_UNIX).map_err(BuildError::Refused)?;
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::{RejectionReason, parse_window_start};

    fn usage() -> BreakageEventBuilder {
        BreakageEvent::builder(
            "account-limits",
            "anthropic",
            "provider_api",
            "anthropic.oauth_usage",
        )
    }

    fn at(keys: &[&'static str]) -> FieldPath {
        keys.iter().fold(FieldPath::root(), |path, key| path.push_key(key))
    }

    #[test]
    fn probe_envelope_is_valid() {
        assert!(is_release_version(PROBE_APP_VERSION));
        assert_eq!(parse_window_start(PROBE_WINDOW_START), Some(PROBE_NOW_UNIX));
    }

    #[test]
    fn sorts_merges_and_truncates() {
        let event = usage()
            .error_class(ErrorClass::TypeMismatch)
            .changed_field(
                ChangedField::expected(
                    at(&["limits"]).push_array().push_key("resets_at"),
                    Expected::String,
                )
                .observed(Observed::Missing),
            )
            .changed_field(
                ChangedField::expected(at(&["five_hour", "utilization"]), Expected::Number)
                    .observed(Observed::String),
            )
            // Two map keys that both collapse to `*`.
            .changed_field(
                ChangedField::expected(at(&["models", "acct_ab12cd", "used"]), Expected::Number)
                    .observed(Observed::Null),
            )
            .changed_field(
                ChangedField::expected(at(&["models", "acct_cd34ef", "used"]), Expected::Number)
                    .observed(Observed::Missing),
            )
            .build()
            .expect("valid");
        let paths: Vec<_> = event.changed_fields().iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "five_hour.utilization",
                "limits[].resets_at",
                "models.*.used"
            ]
        );
        // `missing` sorts before `null`.
        assert_eq!(event.changed_fields()[2].observed, Observed::Missing);
        assert!(!event.changed_fields_truncated());

        let names = [
            "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
            "juliet", "kilo", "lima", "mike", "november", "oscar", "papa", "quebec",
        ];
        let many =
            names
                .iter()
                .rev()
                .fold(usage().error_class(ErrorClass::MissingField), |b, name| {
                    b.changed_field(
                        ChangedField::expected(at(&[name]), Expected::Present)
                            .observed(Observed::Missing),
                    )
                });
        let event = many.build().expect("valid");
        assert_eq!(event.changed_fields().len(), MAX_CHANGED_FIELDS);
        assert!(event.changed_fields_truncated());
        assert_eq!(event.changed_fields()[0].path, "alpha");
        assert_eq!(event.changed_fields()[15].path, "papa");
    }

    #[test]
    fn refuses_what_the_validator_refuses() {
        assert_eq!(usage().build(), Err(BuildError::MissingErrorClass));
        assert_eq!(
            usage()
                .error_class(ErrorClass::MissingField)
                .changed_field(
                    ChangedField::expected(FieldPath::root(), Expected::Object)
                        .observed(Observed::Missing)
                )
                .build(),
            Err(BuildError::RootPath { index: 0 })
        );
        let reason = |result: Result<BreakageEvent, BuildError>| match result {
            Err(BuildError::Refused(rejection)) => Some(rejection.reason()),
            _ => None,
        };
        // A field class without fields, and an HTTP class with one.
        assert_eq!(
            reason(usage().error_class(ErrorClass::TypeMismatch).build()),
            Some(RejectionReason::InconsistentReport)
        );
        assert_eq!(
            reason(
                usage()
                    .error_class(ErrorClass::Http404)
                    .changed_field(
                        ChangedField::expected(at(&["a"]), Expected::Object)
                            .observed(Observed::Missing)
                    )
                    .build()
            ),
            Some(RejectionReason::InconsistentReport)
        );
        // Unregistered tuples.
        assert_eq!(
            reason(
                BreakageEvent::builder(
                    "account-limits",
                    "openai-chatgpt",
                    "provider_api",
                    "anthropic.oauth_usage"
                )
                .error_class(ErrorClass::Http404)
                .build()
            ),
            Some(RejectionReason::UnregisteredSurface)
        );
        assert_eq!(
            reason(usage().variant("v9").error_class(ErrorClass::Http404).build()),
            Some(RejectionReason::UnregisteredVariant)
        );
        assert_eq!(
            reason(usage().variant("V 1").error_class(ErrorClass::Http404).build()),
            Some(RejectionReason::InvalidCharset)
        );
    }

    #[test]
    fn component_version_only_where_it_fits() {
        let event = usage()
            .error_class(ErrorClass::Http404)
            .component_version("1.2.3")
            .build()
            .expect("valid");
        assert_eq!(event.component_version(), None, "not agent_output");
    }
}

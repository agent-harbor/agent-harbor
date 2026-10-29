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

    /// The event's wire form, which a process that is not the daemon posts to
    /// the daemon's outbox (`POST /api/v1/breakage-reports/outbox`, spec
    /// § Client, "Events, not reports, cross process boundaries"): compact
    /// JSON with the report's members except `client`, `window_start` and
    /// `occurrences`, plus the optional `component_version` and
    /// `changed_fields_truncated` (written only when `true`):
    ///
    /// ```json
    /// {"schema_version":1,"subsystem":"account-limits","provider":"anthropic",
    ///  "collection_path":"provider_api","surface":"anthropic.oauth_usage",
    ///  "variant":"v1","error_class":"type_mismatch",
    ///  "changed_fields":[{"path":"five_hour.utilization","expected":"number","observed":"string"}]}
    /// ```
    ///
    /// [`BreakageEvent::from_json_bytes`] reads it back.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        #[derive(serde::Serialize)]
        struct Wire<'a> {
            schema_version: u32,
            subsystem: &'a str,
            provider: &'a str,
            collection_path: &'a str,
            surface: &'a str,
            variant: &'a str,
            error_class: ErrorClass,
            changed_fields: &'a [ChangedField],
            #[serde(skip_serializing_if = "Option::is_none")]
            component_version: Option<&'a str>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            changed_fields_truncated: bool,
        }
        serde_json::to_vec(&Wire {
            schema_version: SCHEMA_VERSION,
            subsystem: &self.subsystem,
            provider: &self.provider,
            collection_path: &self.collection_path,
            surface: &self.surface,
            variant: &self.variant,
            error_class: self.error_class,
            changed_fields: &self.changed_fields,
            component_version: self.component_version.as_deref(),
            changed_fields_truncated: self.changed_fields_truncated,
        })
    }

    /// Read an event from its wire form ([`BreakageEvent::to_json_bytes`]),
    /// as the daemon's outbox route does with what another process posted.
    ///
    /// The bytes come from outside this process, so they get exactly the
    /// treatment a report gets from the service: at most
    /// [`crate::MAX_REPORT_BYTES`], strict JSON (a repeated member is
    /// refused), a closed member set, then the real validator over a probe
    /// report made of the event and the builder's fixed envelope. Unlike
    /// [`BreakageEventBuilder::build`], nothing is repaired: unsorted or
    /// duplicate changed fields, more than 16 of them, and a
    /// `component_version` that the builder would have dropped are refused.
    ///
    /// The [`Rejection`]'s pointer is into the event (`/component_version`,
    /// `/changed_fields/0/path`, `""` for an unknown member) and, as for a
    /// report, never holds any part of the refused value.
    pub fn from_json_bytes(bytes: &[u8]) -> Result<BreakageEvent, Rejection> {
        use crate::validate::{RejectionReason, parse_strict_json};
        use serde_json::Value;

        // The probe adds the envelope, so the event itself must leave room.
        if bytes.len() > crate::schema::MAX_REPORT_BYTES {
            return Err(Rejection::new(RejectionReason::BodyTooLarge, ""));
        }
        let mut value = parse_strict_json(bytes)?;
        let Some(object) = value.as_object_mut() else {
            return Err(Rejection::new(RejectionReason::InvalidType, ""));
        };
        if object.keys().any(|key| !EVENT_MEMBERS.contains(&key.as_str())) {
            // The enclosing object, never the unknown member's name.
            return Err(Rejection::new(RejectionReason::UnknownField, ""));
        }
        let changed_fields_truncated = match object.remove(TRUNCATED_MEMBER) {
            None => false,
            Some(Value::Bool(flag)) => flag,
            Some(_) => {
                return Err(Rejection::new(
                    RejectionReason::InvalidType,
                    format!("/{TRUNCATED_MEMBER}"),
                ));
            }
        };
        let mut client = serde_json::Map::new();
        client.insert("app_version".into(), PROBE_APP_VERSION.into());
        client.insert("component".into(), Component::Daemon.as_str().into());
        client.insert("os_family".into(), OsFamily::Other.as_str().into());
        if let Some(version) = object.remove(COMPONENT_VERSION_MEMBER) {
            client.insert(COMPONENT_VERSION_MEMBER.into(), version);
        }
        object.insert("client".into(), Value::Object(client));
        object.insert("window_start".into(), PROBE_WINDOW_START.into());
        object.insert("occurrences".into(), 1.into());

        let probe = serde_json::to_vec(&value)
            .map_err(|_| Rejection::new(RejectionReason::MalformedJson, ""))?;
        let validated = validate_report_at(&probe, PROBE_NOW_UNIX).map_err(|rejection| {
            // The only `client` member that came from the event.
            let pointer = match rejection.pointer() {
                "/client/component_version" => "/component_version".to_string(),
                // The probe's own envelope is valid by construction, so any
                // other pointer below it would be a bug; name the event.
                other if other.starts_with("/client") => String::new(),
                other => other.to_string(),
            };
            Rejection::new(rejection.reason(), pointer)
        })?;
        let report = validated.report();
        Ok(BreakageEvent {
            subsystem: report.subsystem.clone(),
            provider: report.provider.clone(),
            collection_path: report.collection_path.clone(),
            surface: report.surface.clone(),
            variant: report.variant.clone(),
            error_class: report.error_class,
            changed_fields: report.changed_fields.clone(),
            component_version: report.client.component_version.clone(),
            changed_fields_truncated,
        })
    }
}

/// The event wire form's optional member saying that the parser saw more
/// than [`MAX_CHANGED_FIELDS`] distinct paths.
const TRUNCATED_MEMBER: &str = "changed_fields_truncated";

/// The event wire form's optional member carrying the parsed program's
/// version (`client.component_version` in a report).
const COMPONENT_VERSION_MEMBER: &str = "component_version";

/// Every member of the event wire form, in wire order.
const EVENT_MEMBERS: &[&str] = &[
    "schema_version",
    "subsystem",
    "provider",
    "collection_path",
    "surface",
    "variant",
    "error_class",
    "changed_fields",
    COMPONENT_VERSION_MEMBER,
    TRUNCATED_MEMBER,
];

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

    #[test]
    fn wire_form_round_trips_and_refuses_what_build_would_repair() {
        let event = usage()
            .variant("v1")
            .error_class(ErrorClass::TypeMismatch)
            .changed_field(
                ChangedField::expected(at(&["five_hour", "utilization"]), Expected::Number)
                    .observed(Observed::String),
            )
            .build()
            .expect("valid");
        let bytes = event.to_json_bytes().expect("serializes");
        assert_eq!(
            String::from_utf8(bytes.clone()).expect("utf-8"),
            "{\"schema_version\":1,\"subsystem\":\"account-limits\",\"provider\":\"anthropic\",\
             \"collection_path\":\"provider_api\",\"surface\":\"anthropic.oauth_usage\",\
             \"variant\":\"v1\",\"error_class\":\"type_mismatch\",\"changed_fields\":[{\"path\":\
             \"five_hour.utilization\",\"expected\":\"number\",\"observed\":\"string\"}]}"
        );
        assert_eq!(BreakageEvent::from_json_bytes(&bytes), Ok(event));

        let refused = |text: &str| {
            BreakageEvent::from_json_bytes(text.as_bytes())
                .map(|_| ())
                .map_err(|rejection| (rejection.reason(), rejection.pointer().to_string()))
        };
        let base = String::from_utf8(bytes).expect("utf-8");
        let with = |extra: &str| format!("{},{extra}}}", &base[..base.len() - 1]);
        // A report's envelope is not part of an event.
        assert_eq!(
            refused(&with("\"occurrences\":1")),
            Err((RejectionReason::UnknownField, String::new()))
        );
        assert_eq!(
            refused(&with("\"changed_fields_truncated\":\"yes\"")),
            Err((
                RejectionReason::InvalidType,
                "/changed_fields_truncated".into()
            ))
        );
        assert!(refused(&with("\"changed_fields_truncated\":true")).is_ok());
        // Not agent_output: the builder drops it, the wire form refuses it.
        assert_eq!(
            refused(&with("\"component_version\":\"1.2.3\"")).map_err(|(_, pointer)| pointer),
            Err("/component_version".to_string())
        );
        assert_eq!(
            refused(&with("\"variant\":\"v1\"")),
            Err((RejectionReason::MalformedJson, String::new())),
            "a repeated member"
        );
        assert_eq!(
            refused("[]"),
            Err((RejectionReason::InvalidType, String::new()))
        );
        // A synthetic Anthropic-shaped key, assembled at run time.
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut state: u64 = 0x5b1_2026;
        let filler: String = (0..32)
            .map(|_| {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                char::from(ALPHABET[((state >> 33) % ALPHABET.len() as u64) as usize])
            })
            .collect();
        let key = ["sk-", "ant-", "api03-", &filler].concat();
        let secret = base.replace("five_hour.utilization", &key);
        assert_eq!(
            refused(&secret),
            Err((
                RejectionReason::SecretDetected,
                "/changed_fields/0/path".into()
            )),
            "the detectors run"
        );
    }
}

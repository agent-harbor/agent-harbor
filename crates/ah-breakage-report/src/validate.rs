// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The allow-list validator (`specs/Breakage-Ingestion-API.md` § Privacy
//! enforcement, § Allow-list validation).
//!
//! [`validate_report`] is the one function both sides run: the client before
//! sending (pre-flight) and the ingest service as enforcement. A report that
//! fails any rule is refused whole (§ Reject, never strip).
//!
//! A [`Rejection`] names the reason and a JSON pointer (RFC 6901,
//! <https://www.rfc-editor.org/rfc/rfc6901>) built only from the schema's own
//! member names and array indexes, so it never carries client data: for an
//! unknown member the pointer names the enclosing object, because the
//! member's name is itself client data. The validator never keeps a
//! `serde_json` error message, which quotes the offending input.

use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Serialize, Serializer};
use serde_json::{Map, Number, Value};

use crate::detectors::{Detector, scan_path};
use crate::field_path::{self, PathFault};
use crate::registry::{self, grammar};
use crate::schema::{
    ALLOWED_OCCURRENCES, BreakageReportV1, Component, ErrorClass, Expected, MAX_CHANGED_FIELDS,
    MAX_REPORT_BYTES, Observed, OsFamily, SCHEMA_VERSION, members,
};

/// How far ahead of the validating clock a `window_start` may be (1 hour).
pub const MAX_WINDOW_START_AHEAD_SECONDS: i64 = 3600;

/// How far behind the validating clock a `window_start` may be (7 days).
pub const MAX_WINDOW_START_BEHIND_SECONDS: i64 = 7 * 24 * 3600;

/// The longest version string the version grammar admits
/// (`999.999.999-alpha.99`).
pub const MAX_VERSION_BYTES: usize = 20;

/// The length of a `window_start` (`YYYY-MM-DDTHH:00:00Z`).
const WINDOW_START_BYTES: usize = 20;

/// Why a report was refused. The spelling ([`RejectionReason::as_str`]) is the
/// Problem+JSON reason code of spec § Responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RejectionReason {
    /// Larger than [`MAX_REPORT_BYTES`] (HTTP 413).
    BodyTooLarge,
    /// Not UTF-8 JSON, trailing bytes, or a member repeated in one object
    /// (HTTP 400).
    MalformedJson,
    /// A member the schema does not define.
    UnknownField,
    /// A required member is absent.
    MissingField,
    /// A member has the wrong JSON type (`null` included).
    InvalidType,
    /// `schema_version` is not one this build accepts.
    SchemaVersionUnsupported,
    /// The subsystem is not in the registry.
    UnregisteredSubsystem,
    /// The provider is not registered for the subsystem.
    UnregisteredProvider,
    /// The collection path is not registered for the subsystem.
    UnregisteredCollectionPath,
    /// The surface is not registered for `(subsystem, provider, collection_path)`.
    UnregisteredSurface,
    /// The variant is not registered for the surface.
    UnregisteredVariant,
    /// A value outside a closed enum.
    InvalidEnumValue,
    /// A string longer than its grammar admits.
    FieldTooLong,
    /// More than [`MAX_CHANGED_FIELDS`] changed fields.
    TooManyItems,
    /// A string that does not match its field's grammar.
    InvalidCharset,
    /// A field path made of path characters that is not a path.
    InvalidFieldPath,
    /// `changed_fields` not sorted by path, or a path repeated.
    UnsortedOrDuplicateFields,
    /// DS1-DS4, DS8: an id, hash, token or random-looking segment.
    DynamicSegment,
    /// DS5: a known secret shape.
    SecretDetected,
    /// DS6: a host name spelled as segments.
    HostLikePath,
    /// DS7: a path continuing past a credential word.
    ForbiddenWord,
    /// The fields contradict each other or the collection path's rules.
    InconsistentReport,
    /// `window_start` too far ahead of or behind the validating clock.
    TimestampOutOfRange,
    /// `occurrences` is not 1, 10, 100 or 1000.
    OccurrencesOutOfRange,
}

impl RejectionReason {
    /// Every reason, in declaration order.
    pub const ALL: &'static [RejectionReason] = &[
        RejectionReason::BodyTooLarge,
        RejectionReason::MalformedJson,
        RejectionReason::UnknownField,
        RejectionReason::MissingField,
        RejectionReason::InvalidType,
        RejectionReason::SchemaVersionUnsupported,
        RejectionReason::UnregisteredSubsystem,
        RejectionReason::UnregisteredProvider,
        RejectionReason::UnregisteredCollectionPath,
        RejectionReason::UnregisteredSurface,
        RejectionReason::UnregisteredVariant,
        RejectionReason::InvalidEnumValue,
        RejectionReason::FieldTooLong,
        RejectionReason::TooManyItems,
        RejectionReason::InvalidCharset,
        RejectionReason::InvalidFieldPath,
        RejectionReason::UnsortedOrDuplicateFields,
        RejectionReason::DynamicSegment,
        RejectionReason::SecretDetected,
        RejectionReason::HostLikePath,
        RejectionReason::ForbiddenWord,
        RejectionReason::InconsistentReport,
        RejectionReason::TimestampOutOfRange,
        RejectionReason::OccurrencesOutOfRange,
    ];

    /// The reason code.
    pub const fn as_str(self) -> &'static str {
        match self {
            RejectionReason::BodyTooLarge => "body_too_large",
            RejectionReason::MalformedJson => "malformed_json",
            RejectionReason::UnknownField => "unknown_field",
            RejectionReason::MissingField => "missing_field",
            RejectionReason::InvalidType => "invalid_type",
            RejectionReason::SchemaVersionUnsupported => "schema_version_unsupported",
            RejectionReason::UnregisteredSubsystem => "unregistered_subsystem",
            RejectionReason::UnregisteredProvider => "unregistered_provider",
            RejectionReason::UnregisteredCollectionPath => "unregistered_collection_path",
            RejectionReason::UnregisteredSurface => "unregistered_surface",
            RejectionReason::UnregisteredVariant => "unregistered_variant",
            RejectionReason::InvalidEnumValue => "invalid_enum_value",
            RejectionReason::FieldTooLong => "field_too_long",
            RejectionReason::TooManyItems => "too_many_items",
            RejectionReason::InvalidCharset => "invalid_charset",
            RejectionReason::InvalidFieldPath => "invalid_field_path",
            RejectionReason::UnsortedOrDuplicateFields => "unsorted_or_duplicate_fields",
            RejectionReason::DynamicSegment => "dynamic_segment",
            RejectionReason::SecretDetected => "secret_detected",
            RejectionReason::HostLikePath => "host_like_path",
            RejectionReason::ForbiddenWord => "forbidden_word",
            RejectionReason::InconsistentReport => "inconsistent_report",
            RejectionReason::TimestampOutOfRange => "timestamp_out_of_range",
            RejectionReason::OccurrencesOutOfRange => "occurrences_out_of_range",
        }
    }

    /// The reason a detector's finding is reported as.
    pub const fn for_detector(detector: Detector) -> Self {
        match detector {
            Detector::DigitRun
            | Detector::HexRun
            | Detector::MixedWord
            | Detector::LongOrHighEntropyWord
            | Detector::LetterNoise => RejectionReason::DynamicSegment,
            Detector::SecretShape => RejectionReason::SecretDetected,
            Detector::HostLike => RejectionReason::HostLikePath,
            Detector::ForbiddenWord => RejectionReason::ForbiddenWord,
        }
    }
}

impl std::fmt::Display for RejectionReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A refusal: the reason and the JSON pointer of the offending member. It
/// never holds any part of the refused value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("breakage report refused: {reason} at pointer {pointer:?}")]
pub struct Rejection {
    reason: RejectionReason,
    pointer: String,
}

impl Rejection {
    /// A refusal for `reason` at `pointer`. Only this module and the event
    /// wire form (`crate::builder`) build pointers, from schema member names
    /// and indexes.
    pub(crate) fn new(reason: RejectionReason, pointer: impl Into<String>) -> Self {
        Self {
            reason,
            pointer: pointer.into(),
        }
    }

    /// The reason code.
    pub fn reason(&self) -> RejectionReason {
        self.reason
    }

    /// The RFC 6901 pointer of the offending member (`""` is the whole
    /// report; `/client` for an unknown member of `client`).
    pub fn pointer(&self) -> &str {
        &self.pointer
    }
}

/// A report that passed every rule of [`validate_report`]. Its fields are
/// private and it has no public constructor, so code that accepts only a
/// `ValidatedReport` (the service's storage layer) cannot be handed an
/// unvalidated report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedReport {
    report: BreakageReportV1,
    window_start_unix: i64,
}

impl ValidatedReport {
    /// The validated report.
    pub fn report(&self) -> &BreakageReportV1 {
        &self.report
    }

    /// `window_start` as Unix seconds (always a whole hour).
    pub fn window_start_unix(&self) -> i64 {
        self.window_start_unix
    }

    /// The canonical serialization: compact JSON in the schema's member order,
    /// `component_version` omitted when absent.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&self.report)
    }
}

impl Serialize for ValidatedReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.report.serialize(serializer)
    }
}

/// Validate `bytes` against the v1 contract, with the system clock as the
/// reference for `window_start`.
pub fn validate_report(bytes: &[u8]) -> Result<ValidatedReport, Rejection> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        // A clock before 1970 refuses every window_start as out of range,
        // which is the safe failure.
        .unwrap_or(0);
    validate_report_at(bytes, now)
}

/// Validate `bytes` against the v1 contract, with `now_unix` (seconds) as the
/// reference for `window_start`. The steps run in order and stop at the first
/// failure:
///
/// 1. size: at most [`MAX_REPORT_BYTES`];
/// 2. parse: strict UTF-8 JSON (no repeated member), `schema_version`, the
///    closed members of every object (`unknown_field`, `missing_field`),
///    JSON types (`invalid_type`), the integer values (`occurrences`) and the
///    closed enums (`invalid_enum_value`), then the closed serde types;
/// 3. per-field grammars and lengths, the `changed_fields` count and order;
/// 4. registry membership of the `(subsystem, provider, collection_path,
///    surface, variant)` tuple;
/// 5. consistency: `changed_fields` per error class, `component_version` only
///    on `agent_output`, single-segment paths on `proxy_header` and
///    `agent_output`, `window_start` within range;
/// 6. the disguised data detectors on every field path.
pub fn validate_report_at(bytes: &[u8], now_unix: i64) -> Result<ValidatedReport, Rejection> {
    // Step 1.
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(Rejection::new(RejectionReason::BodyTooLarge, ""));
    }
    // Step 2.
    let value = parse_strict_json(bytes)?;
    let report = parse_closed(&value)?;
    // Step 3.
    let window_start_unix = check_grammars(&report)?;
    // Step 4.
    check_registry(&report)?;
    // Step 5.
    check_consistency(&report, window_start_unix, now_unix)?;
    // Step 6.
    for (index, field) in report.changed_fields.iter().enumerate() {
        if let Some(detector) = scan_path(&field.path) {
            return Err(Rejection::new(
                RejectionReason::for_detector(detector),
                format!("/changed_fields/{index}/path"),
            ));
        }
    }
    Ok(ValidatedReport {
        report,
        window_start_unix,
    })
}

// ---------------------------------------------------------------------------
// Step 2: strict parse and closed members
// ---------------------------------------------------------------------------

/// A JSON value parsed without tolerating a repeated member name. RFC 8259
/// §4 leaves duplicates' meaning open and `serde_json::Value` keeps the last
/// one silently, which would strip the other: a report that repeats a member
/// is refused instead.
struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor).map(StrictValue)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite number"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(StrictValue(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut members = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let StrictValue(value) = map.next_value()?;
            if members.insert(key, value).is_some() {
                // The message is discarded by the caller; it names nothing.
                return Err(de::Error::custom("repeated member"));
            }
        }
        Ok(Value::Object(members))
    }
}

/// Parse `bytes` as one strict JSON document. Every failure is
/// `malformed_json`, and the `serde_json` error (which quotes input) is
/// dropped here.
pub(crate) fn parse_strict_json(bytes: &[u8]) -> Result<Value, Rejection> {
    let malformed = || Rejection::new(RejectionReason::MalformedJson, "");
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let StrictValue(value) =
        StrictValue::deserialize(&mut deserializer).map_err(|_| malformed())?;
    deserializer.end().map_err(|_| malformed())?;
    Ok(value)
}

/// `pointer` extended by `member` (schema names only, which need no RFC 6901
/// escaping: none contains `~` or `/`).
fn child(pointer: &str, member: &str) -> String {
    format!("{pointer}/{member}")
}

/// `value` as an object whose members are exactly `allowed` minus any absent
/// `optional` ones.
fn closed_object<'a>(
    value: &'a Value,
    pointer: &str,
    allowed: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, Rejection> {
    let Some(object) = value.as_object() else {
        return Err(Rejection::new(RejectionReason::InvalidType, pointer));
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        // The enclosing object, never the unknown member's name.
        return Err(Rejection::new(RejectionReason::UnknownField, pointer));
    }
    if let Some(missing) = allowed
        .iter()
        .find(|member| !optional.contains(member) && !object.contains_key(**member))
    {
        return Err(Rejection::new(
            RejectionReason::MissingField,
            child(pointer, missing),
        ));
    }
    Ok(object)
}

/// `object`'s member `name`, or `null` when absent. Used after
/// [`closed_object`] has proven the member present, without indexing that
/// could panic.
fn member<'a>(object: &'a Map<String, Value>, name: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    object.get(name).unwrap_or(&NULL)
}

/// The kinds of JSON value the schema's members take.
#[derive(Clone, Copy)]
enum Kind {
    String,
    Integer,
    Array,
    Object,
}

fn has_kind(value: &Value, kind: Kind) -> bool {
    match kind {
        Kind::String => value.is_string(),
        // An integer literal; `1.0` and `1e0` are not integers.
        Kind::Integer => value.is_i64() || value.is_u64(),
        Kind::Array => value.is_array(),
        Kind::Object => value.is_object(),
    }
}

/// Check the JSON kind of each present member of `object`.
fn check_kinds(
    object: &Map<String, Value>,
    pointer: &str,
    kinds: &[(&str, Kind)],
) -> Result<(), Rejection> {
    for (member, kind) in kinds {
        if object.get(*member).is_some_and(|value| !has_kind(value, *kind)) {
            return Err(Rejection::new(
                RejectionReason::InvalidType,
                child(pointer, member),
            ));
        }
    }
    Ok(())
}

/// Check that the string member `member` of `object` is a value of the
/// closed enum whose spellings `is_known` recognizes.
fn check_enum(
    object: &Map<String, Value>,
    pointer: &str,
    member: &str,
    is_known: fn(&str) -> bool,
) -> Result<(), Rejection> {
    match object.get(member).and_then(Value::as_str) {
        Some(wire) if is_known(wire) => Ok(()),
        // Absent optional members never reach here; the kinds were checked.
        _ => Err(Rejection::new(
            RejectionReason::InvalidEnumValue,
            child(pointer, member),
        )),
    }
}

const REPORT_KINDS: &[(&str, Kind)] = &[
    ("schema_version", Kind::Integer),
    ("subsystem", Kind::String),
    ("provider", Kind::String),
    ("collection_path", Kind::String),
    ("surface", Kind::String),
    ("variant", Kind::String),
    ("error_class", Kind::String),
    ("changed_fields", Kind::Array),
    ("client", Kind::Object),
    ("window_start", Kind::String),
    ("occurrences", Kind::Integer),
];

const CLIENT_KINDS: &[(&str, Kind)] = &[
    ("app_version", Kind::String),
    ("component", Kind::String),
    ("os_family", Kind::String),
    ("component_version", Kind::String),
];

const CHANGED_FIELD_KINDS: &[(&str, Kind)] = &[
    ("path", Kind::String),
    ("expected", Kind::String),
    ("observed", Kind::String),
];

/// Step 2 after the strict parse: the closed members, kinds, integer values
/// and enums, then the serde types.
fn parse_closed(value: &Value) -> Result<BreakageReportV1, Rejection> {
    // A report of another schema version is refused as such before its
    // members are judged: a newer client's report has members this build
    // does not know, and `schema_version_unsupported` is what tells it so.
    let other_version = value.get("schema_version").is_some_and(|version| {
        has_kind(version, Kind::Integer) && version.as_u64() != Some(u64::from(SCHEMA_VERSION))
    });
    if other_version {
        return Err(Rejection::new(
            RejectionReason::SchemaVersionUnsupported,
            "/schema_version",
        ));
    }

    let top = closed_object(value, "", members::REPORT, &[])?;
    check_kinds(top, "", REPORT_KINDS)?;
    let client = closed_object(
        member(top, "client"),
        "/client",
        members::CLIENT,
        members::CLIENT_OPTIONAL,
    )?;
    check_kinds(client, "/client", CLIENT_KINDS)?;
    let fields = member(top, "changed_fields").as_array().map(Vec::as_slice).unwrap_or_default();
    for (index, field) in fields.iter().enumerate() {
        let pointer = format!("/changed_fields/{index}");
        let object = closed_object(field, &pointer, members::CHANGED_FIELD, &[])?;
        check_kinds(object, &pointer, CHANGED_FIELD_KINDS)?;
    }

    let occurrences = member(top, "occurrences").as_u64();
    if !occurrences
        .is_some_and(|n| ALLOWED_OCCURRENCES.iter().any(|allowed| u64::from(*allowed) == n))
    {
        return Err(Rejection::new(
            RejectionReason::OccurrencesOutOfRange,
            "/occurrences",
        ));
    }

    check_enum(top, "", "error_class", |w| {
        ErrorClass::from_wire(w).is_some()
    })?;
    for (index, field) in fields.iter().enumerate() {
        let pointer = format!("/changed_fields/{index}");
        // Each element was checked to be an object above.
        if let Some(object) = field.as_object() {
            check_enum(object, &pointer, "expected", |w| {
                Expected::from_wire(w).is_some()
            })?;
            check_enum(object, &pointer, "observed", |w| {
                Observed::from_wire(w).is_some()
            })?;
        }
    }
    check_enum(client, "/client", "component", |w| {
        Component::from_wire(w).is_some()
    })?;
    check_enum(client, "/client", "os_family", |w| {
        OsFamily::from_wire(w).is_some()
    })?;

    // Every rule the closed types encode has been checked with a precise
    // pointer above, so this cannot fail; if it ever does, the report is
    // refused rather than accepted, and the serde message is dropped.
    BreakageReportV1::deserialize(value)
        .map_err(|_| Rejection::new(RejectionReason::InvalidType, ""))
}

// ---------------------------------------------------------------------------
// Step 3: grammars
// ---------------------------------------------------------------------------

static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})(-(alpha|beta|rc|dev)(\.[0-9]{1,2})?)?\z",
    )
    .expect("the version grammar is a valid regular expression")
});

/// Whether `version` matches the release version grammar (spec § Fields,
/// `client.app_version`): three components of at most three digits, an
/// optional `alpha`, `beta`, `rc` or `dev` pre-release with an optional
/// number of at most two digits, nothing else.
pub fn is_release_version(version: &str) -> bool {
    version.len() <= MAX_VERSION_BYTES && VERSION.is_match(version)
}

/// Check one string against a length bound and a grammar.
fn check_string(
    value: &str,
    max_bytes: usize,
    matches: fn(&str) -> bool,
    pointer: &str,
) -> Result<(), Rejection> {
    if value.len() > max_bytes {
        return Err(Rejection::new(RejectionReason::FieldTooLong, pointer));
    }
    if !matches(value) {
        return Err(Rejection::new(RejectionReason::InvalidCharset, pointer));
    }
    Ok(())
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`, <https://howardhinnant.github.io/date_algorithms.html>).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// `window_start` (`YYYY-MM-DDTHH:00:00Z`, a real UTC hour) as Unix seconds.
pub fn parse_window_start(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != WINDOW_START_BYTES {
        return None;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = bytes.get(range)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        Some(part.iter().fold(0i64, |acc, byte| acc * 10 + i64::from(byte - b'0')))
    };
    let separators_ok =
        bytes[4] == b'-' && bytes[7] == b'-' && bytes[10] == b'T' && &bytes[13..] == b":00:00Z";
    if !separators_ok {
        return None;
    }
    let (year, month, day, hour) = (
        digits(0..4)?,
        digits(5..7)?,
        digits(8..10)?,
        digits(11..13)?,
    );
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) || hour > 23 {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600)
}

/// Step 3. Returns `window_start` as Unix seconds.
fn check_grammars(report: &BreakageReportV1) -> Result<i64, Rejection> {
    check_string(
        &report.subsystem,
        grammar::MAX_SUBSYSTEM_OR_PROVIDER_BYTES,
        grammar::is_subsystem_id,
        "/subsystem",
    )?;
    check_string(
        &report.provider,
        grammar::MAX_SUBSYSTEM_OR_PROVIDER_BYTES,
        grammar::is_provider_id,
        "/provider",
    )?;
    check_string(
        &report.collection_path,
        grammar::MAX_COLLECTION_PATH_BYTES,
        grammar::is_collection_path,
        "/collection_path",
    )?;
    check_string(
        &report.surface,
        grammar::MAX_SURFACE_BYTES,
        grammar::is_surface_id,
        "/surface",
    )?;
    check_string(
        &report.variant,
        grammar::MAX_VARIANT_BYTES,
        grammar::is_variant,
        "/variant",
    )?;

    if report.changed_fields.len() > MAX_CHANGED_FIELDS {
        return Err(Rejection::new(
            RejectionReason::TooManyItems,
            "/changed_fields",
        ));
    }
    for (index, field) in report.changed_fields.iter().enumerate() {
        if let Err(fault) = field_path::check_grammar(&field.path) {
            let reason = match fault {
                PathFault::TooLong => RejectionReason::FieldTooLong,
                PathFault::InvalidCharset => RejectionReason::InvalidCharset,
                PathFault::InvalidStructure => RejectionReason::InvalidFieldPath,
            };
            return Err(Rejection::new(
                reason,
                format!("/changed_fields/{index}/path"),
            ));
        }
    }
    // Strictly ascending byte order of the paths: sorted, no duplicates.
    if report.changed_fields.windows(2).any(|pair| pair[0].path >= pair[1].path) {
        return Err(Rejection::new(
            RejectionReason::UnsortedOrDuplicateFields,
            "/changed_fields",
        ));
    }

    check_string(
        &report.client.app_version,
        MAX_VERSION_BYTES,
        is_release_version,
        "/client/app_version",
    )?;
    if let Some(version) = &report.client.component_version {
        check_string(
            version,
            MAX_VERSION_BYTES,
            is_release_version,
            "/client/component_version",
        )?;
    }

    if report.window_start.len() > WINDOW_START_BYTES {
        return Err(Rejection::new(
            RejectionReason::FieldTooLong,
            "/window_start",
        ));
    }
    parse_window_start(&report.window_start)
        .ok_or_else(|| Rejection::new(RejectionReason::InvalidCharset, "/window_start"))
}

// ---------------------------------------------------------------------------
// Steps 4 and 5: registry and consistency
// ---------------------------------------------------------------------------

/// Step 4.
fn check_registry(report: &BreakageReportV1) -> Result<(), Rejection> {
    let subsystem = registry::subsystem(&report.subsystem)
        .ok_or_else(|| Rejection::new(RejectionReason::UnregisteredSubsystem, "/subsystem"))?;
    if !subsystem.has_provider(&report.provider) {
        return Err(Rejection::new(
            RejectionReason::UnregisteredProvider,
            "/provider",
        ));
    }
    if !subsystem.has_collection_path(&report.collection_path) {
        return Err(Rejection::new(
            RejectionReason::UnregisteredCollectionPath,
            "/collection_path",
        ));
    }
    let surface = subsystem
        .surface_for(&report.surface, &report.provider, &report.collection_path)
        .ok_or_else(|| Rejection::new(RejectionReason::UnregisteredSurface, "/surface"))?;
    if !surface.accepts_variant(&report.variant) {
        return Err(Rejection::new(
            RejectionReason::UnregisteredVariant,
            "/variant",
        ));
    }
    Ok(())
}

/// The collection path whose paths are header names.
const PROXY_HEADER: &str = "proxy_header";
/// The collection path whose paths are parser pattern ids.
const AGENT_OUTPUT: &str = "agent_output";

/// Step 5.
fn check_consistency(
    report: &BreakageReportV1,
    window_start_unix: i64,
    now_unix: i64,
) -> Result<(), Rejection> {
    if report.error_class.requires_changed_fields() == report.changed_fields.is_empty() {
        return Err(Rejection::new(
            RejectionReason::InconsistentReport,
            "/changed_fields",
        ));
    }
    if report.client.component_version.is_some() && report.collection_path != AGENT_OUTPUT {
        return Err(Rejection::new(
            RejectionReason::InconsistentReport,
            "/client/component_version",
        ));
    }
    // On `proxy_header` a path is one lower-case header name from the
    // parser's table; on `agent_output` it is one pattern id. Neither has a
    // structure, so a dot, an array marker or a dynamic key there is not a
    // path the parser can produce.
    if report.collection_path == PROXY_HEADER || report.collection_path == AGENT_OUTPUT {
        for (index, field) in report.changed_fields.iter().enumerate() {
            let single_name = field_path::is_identifier(&field.path)
                && (report.collection_path != PROXY_HEADER
                    || !field.path.bytes().any(|b| b.is_ascii_uppercase()));
            if !single_name {
                return Err(Rejection::new(
                    RejectionReason::InconsistentReport,
                    format!("/changed_fields/{index}/path"),
                ));
            }
        }
    }
    let ahead = window_start_unix.saturating_sub(now_unix);
    let behind = now_unix.saturating_sub(window_start_unix);
    if ahead > MAX_WINDOW_START_AHEAD_SECONDS || behind > MAX_WINDOW_START_BEHIND_SECONDS {
        return Err(Rejection::new(
            RejectionReason::TimestampOutOfRange,
            "/window_start",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_start_parses_real_hours_only() {
        assert_eq!(parse_window_start("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_window_start("2026-10-23T14:00:00Z"),
            Some(1_792_764_000)
        );
        assert_eq!(
            parse_window_start("2024-02-29T23:00:00Z"),
            Some(1_709_247_600)
        );
        for bad in [
            "2026-10-23T14:30:00Z",
            "2026-10-23T14:00:01Z",
            "2026-10-23T24:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-00-10T00:00:00Z",
            "2026-10-00T00:00:00Z",
            "2026-10-23 14:00:00Z",
            "2026-10-23T14:00:00+00:00",
            "+026-10-23T14:00:00Z",
            "",
        ] {
            assert_eq!(parse_window_start(bad), None, "{bad}");
        }
    }

    #[test]
    fn release_versions() {
        for good in ["0.7.3", "1.0.0-rc.2", "999.999.999-alpha.99", "0.0.0-dev"] {
            assert!(is_release_version(good), "{good}");
        }
        for bad in [
            "0.7.1000",
            "00.7.3",
            "0.7",
            "0.7.3.1",
            "v0.7.3",
            "0.7.3+abc",
            "0.7.3-rc.100",
            "0.7.3-nightly",
            "0.7.3-rc.",
            " 0.7.3",
        ] {
            assert!(!is_release_version(bad), "{bad}");
        }
    }

    #[test]
    fn every_reason_has_a_distinct_spelling() {
        let mut spellings: Vec<_> = RejectionReason::ALL.iter().map(|r| r.as_str()).collect();
        let before = spellings.len();
        spellings.sort();
        spellings.dedup();
        assert_eq!(spellings.len(), before);
    }

    /// The single-name rule of `proxy_header` and `agent_output` (spec
    /// § Field paths). No surface is registered on either collection path yet
    /// (they arrive server first with their collectors), so step 4 refuses
    /// every such report before step 5 runs, and the integration tests cannot
    /// reach this rule through `validate_report`. It is exercised here
    /// directly, so it is proven before the first header or agent-output
    /// surface is registered.
    #[test]
    fn single_name_paths_on_proxy_header_and_agent_output() {
        let window = parse_window_start("2026-10-23T14:00:00Z").expect("parses");
        let report = |collection_path: &str, path: &str| BreakageReportV1 {
            schema_version: SCHEMA_VERSION,
            subsystem: "account-limits".into(),
            provider: "anthropic".into(),
            collection_path: collection_path.into(),
            surface: "anthropic.oauth_usage".into(),
            variant: "v1".into(),
            error_class: ErrorClass::MissingField,
            changed_fields: vec![crate::schema::ChangedField {
                path: path.into(),
                expected: Expected::Number,
                observed: Observed::Missing,
            }],
            client: crate::schema::ClientInfo {
                app_version: "0.7.3".into(),
                component: Component::Proxy,
                os_family: OsFamily::Linux,
                component_version: None,
            },
            window_start: "2026-10-23T14:00:00Z".into(),
            occurrences: 1,
        };
        let check = |collection_path: &str, path: &str| {
            check_consistency(&report(collection_path, path), window, window).map_err(|r| r.reason)
        };
        let inconsistent = Err(RejectionReason::InconsistentReport);

        assert_eq!(
            check("proxy_header", "anthropic-ratelimit-unified-5h-utilization"),
            Ok(())
        );
        for path in [
            "anthropic-ratelimit-unified-5h-Utilization",
            "x-codex.primary",
            "headers[]",
            "*",
        ] {
            assert_eq!(check("proxy_header", path), inconsistent, "{path}");
        }

        assert_eq!(check("agent_output", "codex_retry_suffix"), Ok(()));
        // Pattern ids are not header names: capitals are allowed here.
        assert_eq!(check("agent_output", "codexRetrySuffix"), Ok(()));
        for path in ["codex.retry_suffix", "lines[]", "*"] {
            assert_eq!(check("agent_output", path), inconsistent, "{path}");
        }

        // Structured paths stay legal on the body collection paths.
        assert_eq!(check("proxy_body", "limits[].resets_at"), Ok(()));
    }

    #[test]
    fn repeated_members_and_trailing_bytes_are_malformed() {
        for body in [
            &br#"{"a":1,"a":2}"#[..],
            b"{} {}",
            b"",
            b"\xff",
            b"[1,2",
            b"NaN",
        ] {
            assert_eq!(
                parse_strict_json(body).map(|_| ()),
                Err(Rejection::new(RejectionReason::MalformedJson, "")),
            );
        }
        assert!(parse_strict_json(br#"{"a":{"b":[1,2.5,"x",null,true]}}"#).is_ok());
    }
}

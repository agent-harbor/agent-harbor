// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The closed v1 report types (`specs/Breakage-Ingestion-API.md` § Report
//! contract v1, § Fields).
//!
//! Every object is deserialized with `deny_unknown_fields`, and no field holds
//! free text: the strings are registry ids, closed enums, field paths or
//! versions, each with a grammar that [`crate::validate_report`] enforces.
//! These types alone accept values the contract refuses (any string as a
//! surface, any integer as `occurrences`); only a
//! [`crate::ValidatedReport`] has passed every rule.
//!
//! There is deliberately **no report id** and no client-supplied fingerprint:
//! both would be opaque, unverifiable bytes on every report (spec § Fields).

use serde::{Deserialize, Serialize};

/// The report schema version this build produces and accepts.
pub const SCHEMA_VERSION: u32 = 1;

/// The largest accepted report body, in bytes (8 KiB).
pub const MAX_REPORT_BYTES: usize = 8 * 1024;

/// The most entries `changed_fields` may hold.
pub const MAX_CHANGED_FIELDS: usize = 16;

/// The longest accepted field path, in bytes.
pub const MAX_FIELD_PATH_BYTES: usize = 160;

/// The most `.`-separated segments a field path may have.
pub const MAX_FIELD_PATH_SEGMENTS: usize = 8;

/// The accepted values of `occurrences`: the hour's event count rounded down
/// to a power of ten, so the passive paths do not measure the operator's agent
/// use (spec § Fields).
pub const ALLOWED_OCCURRENCES: [u32; 4] = [1, 10, 100, 1000];

/// Declares a closed string enum whose wire spellings are written once and
/// shared by serde, [`as_str`](ErrorClass::as_str) and the `ALL` table, so the
/// validator, the serializer and the tests cannot disagree on a spelling.
macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $wire:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
        pub enum $name {
            $( $(#[$vmeta])* #[serde(rename = $wire)] $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[ $( $name::$variant, )+ ];

            /// The wire spelling.
            pub const fn as_str(self) -> &'static str {
                match self { $( $name::$variant => $wire, )+ }
            }

            /// The value spelled `wire`, if it is one.
            pub fn from_wire(wire: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.as_str() == wire)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

wire_enum! {
    /// What broke (spec § Error classes). Closed and versioned with the schema.
    ErrorClass {
        /// A member the parser requires is absent.
        MissingField => "missing_field",
        /// A member has another JSON type than the parser requires.
        TypeMismatch => "type_mismatch",
        /// A member's value is outside the parser's accepted range.
        ValueOutOfRange => "value_out_of_range",
        /// A member read as an enum has a value the parser does not know.
        UnknownEnumValue => "unknown_enum_value",
        /// A browser collector could not find a page element it reads.
        DomElementMissing => "dom_element_missing",
        /// A page element's content could not be read as the expected type.
        DomValueUnparseable => "dom_value_unparseable",
        /// No known variant matched, and no single member can be blamed.
        UnknownVariant => "unknown_variant",
        /// The body is not JSON (or not the expected document type) at all.
        UnparseableBody => "unparseable_body",
        /// The body exceeds the parser's bound.
        BodyTooLarge => "body_too_large",
        /// A 3xx where the surface used to answer 2xx.
        UnexpectedRedirect => "unexpected_redirect",
        /// A 2xx with a media type the parser does not read.
        UnexpectedContentType => "unexpected_content_type",
        /// Persistent 401 on a credential the subsystem believes valid.
        Http401 => "http_401",
        /// Persistent 403.
        Http403 => "http_403",
        /// The surface answers 404.
        Http404 => "http_404",
        /// The surface answers 410.
        Http410 => "http_410",
        /// Persistent throttling beyond the announced `Retry-After`.
        Http429 => "http_429",
        /// Persistent 5xx.
        Http5xx => "http_5xx",
        /// Any other unexpected status.
        HttpOther => "http_other",
    }
}

impl ErrorClass {
    /// Whether this class names members (`changed_fields` non-empty) rather
    /// than the whole response (`changed_fields` empty). The validator refuses
    /// a report whose `changed_fields` disagrees (`inconsistent_report`).
    pub const fn requires_changed_fields(self) -> bool {
        matches!(
            self,
            ErrorClass::MissingField
                | ErrorClass::TypeMismatch
                | ErrorClass::ValueOutOfRange
                | ErrorClass::UnknownEnumValue
                | ErrorClass::DomElementMissing
                | ErrorClass::DomValueUnparseable
        )
    }
}

wire_enum! {
    /// What the parser expected at a field path.
    Expected {
        /// A JSON object.
        Object => "object",
        /// A JSON array.
        Array => "array",
        /// A string.
        String => "string",
        /// A number.
        Number => "number",
        /// A boolean.
        Bool => "bool",
        /// One of the parser's known enum values.
        Enum => "enum",
        /// Any value, as long as the member is present.
        Present => "present",
    }
}

wire_enum! {
    /// What was found at a field path the parser expects.
    Observed {
        /// The member is absent.
        Missing => "missing",
        /// The member is `null`.
        Null => "null",
        /// A JSON object.
        Object => "object",
        /// A JSON array.
        Array => "array",
        /// A string.
        String => "string",
        /// A number.
        Number => "number",
        /// A boolean.
        Bool => "bool",
        /// A value of the expected type outside the accepted range.
        OutOfRange => "out_of_range",
        /// A value of the expected type that could not be read.
        Unparseable => "unparseable",
        /// An enum value the parser does not know.
        UnknownValue => "unknown_value",
    }
}

wire_enum! {
    /// The AH process that observed the breakage.
    Component {
        /// The device daemon.
        Daemon => "daemon",
        /// The `ah` CLI.
        Cli => "cli",
        /// The LLM API proxy.
        Proxy => "proxy",
        /// The GUI.
        Gui => "gui",
        /// A self-hosted AH server.
        Server => "server",
    }
}

wire_enum! {
    /// The operating system family. Never a version or a distribution.
    OsFamily {
        /// Linux.
        Linux => "linux",
        /// macOS.
        Macos => "macos",
        /// Windows.
        Windows => "windows",
        /// Anything else.
        Other => "other",
    }
}

/// One member that broke: where (a structural [field path](crate::field_path)),
/// what the parser expected and what it found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ChangedField {
    /// The field path (spec § Field paths): identifiers, `[]` and `*` joined
    /// by `.`; at most 160 bytes and 8 segments.
    pub path: String,
    /// What the parser expected.
    pub expected: Expected,
    /// What it found.
    pub observed: Observed,
}

/// The reporting process: versions, component and OS family.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct ClientInfo {
    /// The AH release version (`0.7.3`, `1.0.0-rc.2`); no build metadata.
    pub app_version: String,
    /// The AH process.
    pub component: Component,
    /// The operating system family.
    pub os_family: OsFamily,
    /// The version of the external program whose output was parsed; only on
    /// `agent_output` reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component_version: Option<String>,
}

/// A breakage report, schema v1 (spec § Report contract v1). Field order is
/// the wire order of the canonical serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct BreakageReportV1 {
    /// Always [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// A registered subsystem id.
    pub subsystem: String,
    /// A provider registered for the subsystem.
    pub provider: String,
    /// A collection path registered for the subsystem.
    pub collection_path: String,
    /// A surface registered for `(subsystem, provider, collection_path)`.
    pub surface: String,
    /// A variant registered for the surface, or `unknown`.
    pub variant: String,
    /// What broke.
    pub error_class: ErrorClass,
    /// 0 to 16 members, sorted by path, without duplicate paths.
    pub changed_fields: Vec<ChangedField>,
    /// The reporting process.
    pub client: ClientInfo,
    /// The start of the aggregation hour, `YYYY-MM-DDTHH:00:00Z`.
    pub window_start: String,
    /// The hour's event count rounded down to a power of ten (1, 10, 100, 1000).
    pub occurrences: u32,
}

/// The member names of each closed object, in wire order. The validator's
/// structural pass uses them to name the offending member in a refusal
/// without echoing client data; a unit test keeps them equal to the serde
/// field names of the types above.
pub(crate) mod members {
    /// Top-level members of [`super::BreakageReportV1`].
    pub(crate) const REPORT: &[&str] = &[
        "schema_version",
        "subsystem",
        "provider",
        "collection_path",
        "surface",
        "variant",
        "error_class",
        "changed_fields",
        "client",
        "window_start",
        "occurrences",
    ];
    /// Members of [`super::ClientInfo`]; the last one is optional.
    pub(crate) const CLIENT: &[&str] =
        &["app_version", "component", "os_family", "component_version"];
    /// Optional members of [`super::ClientInfo`].
    pub(crate) const CLIENT_OPTIONAL: &[&str] = &["component_version"];
    /// Members of [`super::ChangedField`].
    pub(crate) const CHANGED_FIELD: &[&str] = &["path", "expected", "observed"];
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_report() -> BreakageReportV1 {
        BreakageReportV1 {
            schema_version: 1,
            subsystem: "account-limits".into(),
            provider: "anthropic".into(),
            collection_path: "agent_output".into(),
            surface: "anthropic.oauth_usage".into(),
            variant: "v1".into(),
            error_class: ErrorClass::TypeMismatch,
            changed_fields: vec![ChangedField {
                path: "a".into(),
                expected: Expected::Number,
                observed: Observed::String,
            }],
            client: ClientInfo {
                app_version: "0.7.3".into(),
                component: Component::Daemon,
                os_family: OsFamily::Linux,
                component_version: Some("1.2.3".into()),
            },
            window_start: "2026-10-23T14:00:00Z".into(),
            occurrences: 1,
        }
    }

    fn keys(value: &serde_json::Value) -> Vec<String> {
        value.as_object().expect("an object").keys().cloned().collect()
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        names.sort();
        names
    }

    #[test]
    fn member_tables_match_the_serde_types() {
        let value = serde_json::to_value(full_report()).expect("serializes");
        // serde_json's map is ordered by key unless `preserve_order` is on, so
        // compare as sorted sets.
        let mut top = keys(&value);
        top.sort();
        assert_eq!(top, sorted(members::REPORT));
        let mut client = keys(&value["client"]);
        client.sort();
        assert_eq!(client, sorted(members::CLIENT));
        let mut field = keys(&value["changed_fields"][0]);
        field.sort();
        assert_eq!(field, sorted(members::CHANGED_FIELD));
        assert!(members::CLIENT_OPTIONAL.iter().all(|name| members::CLIENT.contains(name)));
    }

    #[test]
    fn wire_spellings_agree_with_serde() {
        fn check<T>(all: &[T], as_str: fn(&T) -> &'static str)
        where
            T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
        {
            for value in all {
                let wire = serde_json::to_value(value).expect("serializes");
                assert_eq!(wire, serde_json::Value::String(as_str(value).to_string()));
                let back: T = serde_json::from_value(wire).expect("deserializes");
                assert_eq!(&back, value);
            }
        }
        check(ErrorClass::ALL, |v| v.as_str());
        check(Expected::ALL, |v| v.as_str());
        check(Observed::ALL, |v| v.as_str());
        check(Component::ALL, |v| v.as_str());
        check(OsFamily::ALL, |v| v.as_str());
        assert_eq!(ErrorClass::from_wire("http_5xx"), Some(ErrorClass::Http5xx));
        assert_eq!(ErrorClass::from_wire("HTTP_5XX"), None);
    }

    #[test]
    fn field_classes_require_changed_fields() {
        let field_classes: Vec<_> = ErrorClass::ALL
            .iter()
            .filter(|class| class.requires_changed_fields())
            .map(|class| class.as_str())
            .collect();
        assert_eq!(
            field_classes,
            [
                "missing_field",
                "type_mismatch",
                "value_out_of_range",
                "unknown_enum_value",
                "dom_element_missing",
                "dom_value_unparseable"
            ]
        );
    }
}

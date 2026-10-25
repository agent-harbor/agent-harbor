// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Breakage telemetry: the account limits side of the breakage report
//! contract (`specs/Account-Limits-Dashboard.md` § Collector health,
//! "Breakage telemetry"; `specs/Breakage-Ingestion-API.md` § Account limits
//! handoff; milestone AL22 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! This module is pure: it describes what broke and turns it into a
//! [`BreakageEvent`] through the contract's own builder, which runs the real
//! validator. Whether an event is built at all (the operator's consent), and
//! where it goes (the daemon's outbox), is the caller's: the scheduler in
//! the daemon, and the proxy recorder over the daemon's local route.
//!
//! * [`DriftDetail`] is what a parser knows at the point it fails: the error
//!   class, the variant it recognised (or `unknown`) and the expected members
//!   that failed, as [`FieldChange`]s whose paths are built from the parser's
//!   own member names ([`ah_breakage_report::FieldPath::push_key`] takes a
//!   `&'static str`). It never holds a value, a body, a page or a screen.
//! * [`Breakage`] is one reportable occurrence: a drift, or an HTTP status
//!   under the handoff's persistence rules ([`breakage_of`]).
//! * [`ReportLimiter`] bounds how many events one process hands the daemon
//!   per hour, so a passive path that fails on every response costs a few
//!   local requests an hour, not one per response.
//!
//! The privacy rules (spec § Breakage telemetry, rules 1-4) hold by
//! construction: every string an event carries is a registry id, a variant
//! id, an error class, a type name or a path made of the parser's member
//! names, and the builder refuses anything else.

use std::collections::HashMap;

use ah_breakage_report::registry::ACCOUNT_LIMITS;
use ah_breakage_report::{
    BreakageEvent, BuildError, ChangedField, ErrorClass, Expected, FieldChange, FieldPath, Observed,
};

use crate::collector::{CollectError, CollectorRank, HttpStatusClass};
use crate::model::LimitSource;
use crate::schedule::BACKOFF_CAP_MS;
use crate::variants::{FieldClass, UNKNOWN_VARIANT, VariantError};

/// The breakage registry's id of this subsystem.
pub const SUBSYSTEM: &str = "account-limits";

/// How many consecutive throttles, each after the previous `Retry-After` was
/// honoured, make a persistent `http_429` (the handoff's rule).
pub const PERSISTENT_THROTTLES: u32 = 3;

/// The window in which proxied traffic of an account must have succeeded for
/// a provider API 401 or 403 on it to be reported (the handoff's rule).
pub const PROXY_SUCCESS_WINDOW_MS: i64 = 60 * 60 * 1000;

/// What a parser knows about a drift at the point it failed (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftDetail {
    /// What broke, as the report contract's closed enum.
    pub error_class: ErrorClass,
    /// The recognised variant's id, or `unknown`.
    pub variant: &'static str,
    /// The expected members that failed, empty for the classes that name
    /// none (`unknown_variant`, `unparseable_body`, `body_too_large`,
    /// `unexpected_redirect`). Built from the parser's own member names.
    pub changed_fields: Vec<FieldChange>,
}

/// How a parse failure's [`FieldClass`] reads as a report's error class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassMapping {
    /// A JSON document (a usage body, a page's JSON, an agent's structured
    /// answer): `missing_field`, `type_mismatch`, `value_out_of_range`.
    Document,
    /// A page's logical elements (the browser collector's DOM fallback):
    /// `dom_element_missing`, `dom_value_unparseable`, `value_out_of_range`.
    Dom,
}

impl ClassMapping {
    /// The report class of `class`.
    pub fn error_class(self, class: FieldClass) -> ErrorClass {
        match (self, class) {
            (ClassMapping::Document, FieldClass::MissingField) => ErrorClass::MissingField,
            (ClassMapping::Document, FieldClass::TypeMismatch) => ErrorClass::TypeMismatch,
            (ClassMapping::Dom, FieldClass::MissingField) => ErrorClass::DomElementMissing,
            (ClassMapping::Dom, FieldClass::TypeMismatch) => ErrorClass::DomValueUnparseable,
            (_, FieldClass::OutOfRange) => ErrorClass::ValueOutOfRange,
        }
    }
}

/// What an anchor-level field expected and found, for a parser that knows
/// the class of a failure but not the member: its anchor was expected
/// present, and was missing, unreadable or out of range.
fn anchor_change(anchor: FieldPath, class: FieldClass) -> FieldChange {
    let (expected, observed) = match class {
        FieldClass::MissingField => (Expected::Present, Observed::Missing),
        FieldClass::TypeMismatch => (Expected::Present, Observed::Unparseable),
        FieldClass::OutOfRange => (Expected::Number, Observed::OutOfRange),
    };
    ChangedField::expected(anchor, expected).observed(observed)
}

impl DriftDetail {
    /// No known variant matched, or more than one did.
    pub fn unknown_variant() -> Self {
        Self::of_class(ErrorClass::UnknownVariant)
    }

    /// A drift of a class that names no member (`unknown_variant`,
    /// `unparseable_body`, `body_too_large`, `unexpected_redirect`,
    /// `unexpected_content_type`), with no variant recognised.
    pub fn of_class(error_class: ErrorClass) -> Self {
        DriftDetail {
            error_class,
            variant: UNKNOWN_VARIANT,
            changed_fields: Vec::new(),
        }
    }

    /// The drift of a usage body (`crate::bodies`), whose parse failures
    /// name the member that failed. A recognised body whose failure names
    /// no member (its root is not an object) is `unparseable_body`: it is
    /// not the expected document type.
    pub fn of_body(error: &VariantError) -> Self {
        match error {
            VariantError::UnknownVariant { .. } => Self::unknown_variant(),
            VariantError::Parse {
                variant,
                class,
                field: Some(field),
            } => DriftDetail {
                error_class: ClassMapping::Document.error_class(*class),
                variant,
                changed_fields: vec![field.clone()],
            },
            VariantError::Parse {
                variant,
                field: None,
                ..
            } => DriftDetail {
                error_class: ErrorClass::UnparseableBody,
                variant,
                changed_fields: Vec::new(),
            },
        }
    }

    /// The drift of a parser whose failures may not name their member (a
    /// page, a screen): such a failure names `anchor`, the parser's own
    /// logical field or pattern id for the recognised variant, instead.
    pub fn of_anchored(error: &VariantError, mapping: ClassMapping, anchor: FieldPath) -> Self {
        match error {
            VariantError::UnknownVariant { .. } => Self::unknown_variant(),
            VariantError::Parse {
                variant,
                class,
                field,
            } => DriftDetail {
                error_class: mapping.error_class(*class),
                variant,
                changed_fields: vec![
                    field.clone().unwrap_or_else(|| anchor_change(anchor, *class)),
                ],
            },
        }
    }

    /// The error class's spelling.
    pub fn error_class_str(&self) -> &'static str {
        self.error_class.as_str()
    }
}

/// The collection path a source reads through, for the sources that observe
/// a provider surface (`legacy_accounts_toml` and `credential_metadata` do
/// not).
pub fn collection_path(source: LimitSource) -> Option<&'static str> {
    match source {
        LimitSource::ProxyHeader
        | LimitSource::ProxyBody
        | LimitSource::ProviderApi
        | LimitSource::BrowserPage
        | LimitSource::AgentOutput => Some(source.as_str()),
        LimitSource::LegacyAccountsToml | LimitSource::CredentialMetadata => None,
    }
}

/// The provider the registry names for `surface` read through
/// `collection_path`; `None` when the registry does not hold the pair.
pub fn registered_provider(surface: &str, collection_path: &str) -> Option<&'static str> {
    ACCOUNT_LIMITS
        .surfaces
        .iter()
        .find(|spec| spec.id == surface && spec.collection_paths.contains(&collection_path))
        .map(|spec| spec.provider)
}

/// Why no event could be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    /// The source is not a collection path, or the registry holds no such
    /// surface on it (a collector added without its registry entry).
    #[error("the {surface} surface is not registered for this collection path")]
    Unregistered {
        /// The surface id.
        surface: &'static str,
    },
    /// The contract's builder refused the event.
    #[error("the breakage event was refused: {0}")]
    Refused(#[from] BuildError),
}

/// One reportable occurrence on a surface (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Breakage {
    /// A drift, as the parser described it.
    Drift {
        /// The surface id (the collector id of an API collector).
        surface: &'static str,
        /// What drifted.
        detail: DriftDetail,
    },
    /// A persistent HTTP status (one of the `http_*` classes).
    Http {
        /// The surface id.
        surface: &'static str,
        /// The class.
        class: ErrorClass,
    },
}

impl Breakage {
    /// The surface.
    pub fn surface(&self) -> &'static str {
        match self {
            Breakage::Drift { surface, .. } | Breakage::Http { surface, .. } => surface,
        }
    }

    /// The error class.
    pub fn error_class(&self) -> ErrorClass {
        match self {
            Breakage::Drift { detail, .. } => detail.error_class,
            Breakage::Http { class, .. } => *class,
        }
    }

    /// The event for this occurrence observed through `source`.
    /// `component_version` is the parsed program's version (an agent's, on
    /// `agent_output`); the builder drops one that does not fit the release
    /// grammar, and any on another collection path.
    pub fn event(
        &self,
        source: LimitSource,
        component_version: Option<&str>,
    ) -> Result<BreakageEvent, EventError> {
        let surface = self.surface();
        let path = collection_path(source).ok_or(EventError::Unregistered { surface })?;
        let provider =
            registered_provider(surface, path).ok_or(EventError::Unregistered { surface })?;
        let mut builder = BreakageEvent::builder(SUBSYSTEM, provider, path, surface)
            .error_class(self.error_class());
        if let Breakage::Drift { detail, .. } = self {
            builder = builder.variant(detail.variant);
            for field in &detail.changed_fields {
                builder = builder.changed_field(field.clone());
            }
        }
        if let Some(version) = component_version {
            builder = builder.component_version(version);
        }
        Ok(builder.build()?)
    }
}

/// What the scheduler knows when it judges an HTTP status (the handoff's
/// persistence rules).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpEvidence {
    /// The access credential of the call had expired.
    pub credential_expired: bool,
    /// Proxied traffic of the same account succeeded within
    /// [`PROXY_SUCCESS_WINDOW_MS`] (a passive observation of it exists).
    pub proxy_succeeded_recently: bool,
    /// Consecutive throttles of this collector on this account, this one
    /// included. The scheduler calls no sooner than `Retry-After`, so each
    /// one after the first outlasted the previous announcement.
    pub consecutive_throttles: u32,
    /// The backoff this failure set, in milliseconds.
    pub backoff_ms: i64,
}

/// Whether judging `error` needs [`HttpEvidence::proxy_succeeded_recently`]
/// (a store read the caller makes only then).
pub fn needs_proxy_evidence(error: &CollectError) -> bool {
    matches!(
        error,
        CollectError::Invalid {
            status: Some(HttpStatusClass::Unauthorized)
        } | CollectError::NoUsageScope
    )
}

/// The reportable occurrence a collection that failed with `error` makes,
/// if any (spec § Breakage telemetry, "What is reported"; the handoff's
/// rules). `collector` is the collector's id, which is the surface of a
/// provider API collector; `rank` is the collector's.
///
/// * every drift, on every collection path;
/// * `http_404` and `http_410` on the first occurrence;
/// * `http_401` (an [`CollectError::Invalid`] that a 401 answered) and
///   `http_403` (a usage endpoint's 403, [`CollectError::NoUsageScope`]) only
///   on a provider API collection whose credential had not expired and
///   whose account's proxied traffic succeeded within the last hour;
/// * `http_429` only once [`PERSISTENT_THROTTLES`] consecutive throttles
///   each outlasted the announced `Retry-After`;
/// * `http_5xx` only once the backoff reached its cap ([`BACKOFF_CAP_MS`]).
///
/// Never: `SignedOut`, any other `Invalid`, `Unsupported`,
/// `CredentialExpiredAwaitingAgentRefresh`, a transport failure without a
/// status, and an unexpected status other than the ones above
/// (`http_other` has no persistence rule in the handoff).
pub fn breakage_of(
    error: &CollectError,
    collector: &'static str,
    rank: CollectorRank,
    evidence: &HttpEvidence,
) -> Option<Breakage> {
    let http = |class| {
        Some(Breakage::Http {
            surface: collector,
            class,
        })
    };
    let api_credential_trusted = rank == CollectorRank::ProviderApi
        && !evidence.credential_expired
        && evidence.proxy_succeeded_recently;
    match error {
        CollectError::Drift { surface, detail } => Some(Breakage::Drift {
            surface,
            detail: detail.clone(),
        }),
        CollectError::Invalid {
            status: Some(HttpStatusClass::Unauthorized),
        } if api_credential_trusted => http(ErrorClass::Http401),
        CollectError::NoUsageScope if api_credential_trusted => http(ErrorClass::Http403),
        CollectError::Throttled { .. }
            if rank == CollectorRank::ProviderApi
                && evidence.consecutive_throttles >= PERSISTENT_THROTTLES =>
        {
            http(ErrorClass::Http429)
        }
        CollectError::Transport {
            status: Some(status),
            ..
        } if rank == CollectorRank::ProviderApi => match status {
            HttpStatusClass::NotFound => http(ErrorClass::Http404),
            HttpStatusClass::Gone => http(ErrorClass::Http410),
            HttpStatusClass::ServerError if evidence.backoff_ms >= BACKOFF_CAP_MS => {
                http(ErrorClass::Http5xx)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The most events of one kind a process hands the daemon in an hour.
///
/// The daemon's outbox counts occurrences and sends only their order of
/// magnitude (1, 10, 100, 1000). On the passive paths an exact count would
/// measure how much the operator used an agent that hour (spec § Fields,
/// `occurrences`), so a process stops at 10: "this fails on every response"
/// is as visible at 10 as at 1000.
pub const MAX_EVENTS_PER_KEY_PER_HOUR: u32 = 10;

/// The most events a process hands the daemon in an hour, over every kind
/// (twice the outbox's 32 keys an hour, so that a burst of distinct drifts
/// still fills the outbox's bound and no more).
pub const MAX_EVENTS_PER_HOUR: u32 = 64;

/// A per-process, per-hour bound on the events handed to the daemon
/// (module docs): at most [`MAX_EVENTS_PER_KEY_PER_HOUR`] of one event and
/// [`MAX_EVENTS_PER_HOUR`] in all, counted in UTC hours of the caller's
/// clock. The rest are counted ([`ReportLimiter::refused`]) and dropped:
/// breakage recurs, so a dropped event costs nothing.
#[derive(Debug, Default)]
pub struct ReportLimiter {
    hour: Option<i64>,
    per_key: HashMap<Vec<u8>, u32>,
    total: u32,
    refused: u64,
}

impl ReportLimiter {
    /// An empty limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `event`, observed at `now_ms`, may be handed on. An admitted
    /// event is counted.
    pub fn admit(&mut self, event: &BreakageEvent, now_ms: i64) -> bool {
        let hour = now_ms.div_euclid(60 * 60 * 1000);
        if self.hour != Some(hour) {
            self.hour = Some(hour);
            self.per_key.clear();
            self.total = 0;
        }
        // The wire form is the event's identity (its fields, sorted).
        let Ok(key) = event.to_json_bytes() else {
            self.refused = self.refused.saturating_add(1);
            return false;
        };
        let count = self.per_key.get(&key).copied().unwrap_or(0);
        if self.total >= MAX_EVENTS_PER_HOUR || count >= MAX_EVENTS_PER_KEY_PER_HOUR {
            self.refused = self.refused.saturating_add(1);
            return false;
        }
        self.per_key.insert(key, count + 1);
        self.total += 1;
        true
    }

    /// How many events were refused since the limiter was made.
    pub fn refused(&self) -> u64 {
        self.refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variants::FieldClass;

    fn drift(class: FieldClass) -> CollectError {
        CollectError::drift(
            "anthropic.oauth_usage",
            DriftDetail::of_body(&VariantError::Parse {
                variant: "v1",
                class,
                field: Some(
                    ChangedField::expected(
                        FieldPath::root().push_key("five_hour").push_key("utilization"),
                        Expected::Number,
                    )
                    .observed(Observed::String),
                ),
            }),
        )
    }

    #[test]
    fn a_body_drift_makes_a_validated_provider_api_event() {
        let breakage = breakage_of(
            &drift(FieldClass::TypeMismatch),
            "anthropic.oauth_usage",
            CollectorRank::ProviderApi,
            &HttpEvidence::default(),
        )
        .expect("every drift is reported");
        let event = breakage.event(LimitSource::ProviderApi, None).expect("valid");
        assert_eq!(event.provider(), "anthropic");
        assert_eq!(event.collection_path(), "provider_api");
        assert_eq!(event.variant(), "v1");
        assert_eq!(event.error_class(), ErrorClass::TypeMismatch);
        assert_eq!(event.changed_fields()[0].path, "five_hour.utilization");
        // The same surface through the proxy is `proxy_body`.
        let passive = breakage.event(LimitSource::ProxyBody, None).expect("valid");
        assert_eq!(passive.collection_path(), "proxy_body");
        // Not a collection path.
        assert!(matches!(
            breakage.event(LimitSource::LegacyAccountsToml, None),
            Err(EventError::Unregistered { .. })
        ));
    }

    #[test]
    fn http_statuses_follow_the_handoff_rules() {
        let surface = "anthropic.oauth_usage";
        let api = CollectorRank::ProviderApi;
        let not_found = CollectError::Transport {
            code: "status_other",
            status: Some(HttpStatusClass::NotFound),
        };
        let gone = CollectError::Transport {
            code: "status_other",
            status: Some(HttpStatusClass::Gone),
        };
        let quiet = HttpEvidence::default();
        let class = |error: &CollectError, rank, evidence: &HttpEvidence| {
            breakage_of(error, surface, rank, evidence).map(|b| b.error_class())
        };
        assert_eq!(class(&not_found, api, &quiet), Some(ErrorClass::Http404));
        assert_eq!(class(&gone, api, &quiet), Some(ErrorClass::Http410));
        // A 418 has no rule.
        let other = CollectError::Transport {
            code: "status_other",
            status: Some(HttpStatusClass::Other),
        };
        assert_eq!(class(&other, api, &quiet), None);

        // 401/403: only with a live credential whose proxy traffic worked.
        let unauthorized = CollectError::Invalid {
            status: Some(HttpStatusClass::Unauthorized),
        };
        let trusted = HttpEvidence {
            proxy_succeeded_recently: true,
            ..quiet
        };
        assert!(needs_proxy_evidence(&unauthorized));
        assert!(needs_proxy_evidence(&CollectError::NoUsageScope));
        assert_eq!(class(&unauthorized, api, &quiet), None);
        assert_eq!(
            class(&unauthorized, api, &trusted),
            Some(ErrorClass::Http401)
        );
        assert_eq!(
            class(&CollectError::NoUsageScope, api, &trusted),
            Some(ErrorClass::Http403)
        );
        let expired = HttpEvidence {
            credential_expired: true,
            ..trusted
        };
        assert_eq!(class(&unauthorized, api, &expired), None);
        assert_eq!(class(&CollectError::INVALID, api, &trusted), None);
        assert_eq!(
            class(&unauthorized, CollectorRank::BrowserPage, &trusted),
            None
        );

        // 429: the third consecutive throttle.
        let throttled = CollectError::Throttled { retry_after: None };
        for (streak, expected) in [
            (1, None),
            (2, None),
            (3, Some(ErrorClass::Http429)),
            (4, Some(ErrorClass::Http429)),
        ] {
            let evidence = HttpEvidence {
                consecutive_throttles: streak,
                ..quiet
            };
            assert_eq!(
                class(&throttled, api, &evidence),
                expected,
                "streak {streak}"
            );
        }

        // 5xx: once the backoff is capped.
        let server = CollectError::Transport {
            code: "status_5xx",
            status: Some(HttpStatusClass::ServerError),
        };
        assert_eq!(
            class(
                &server,
                api,
                &HttpEvidence {
                    backoff_ms: BACKOFF_CAP_MS - 1,
                    ..quiet
                }
            ),
            None
        );
        assert_eq!(
            class(
                &server,
                api,
                &HttpEvidence {
                    backoff_ms: BACKOFF_CAP_MS,
                    ..quiet
                }
            ),
            Some(ErrorClass::Http5xx)
        );

        // Never reported.
        for error in [
            CollectError::SignedOut,
            CollectError::Unsupported,
            CollectError::CredentialExpiredAwaitingAgentRefresh,
            CollectError::transport("connect"),
            CollectError::transport("timeout"),
            CollectError::transport("body"),
        ] {
            let everything = HttpEvidence {
                proxy_succeeded_recently: true,
                consecutive_throttles: 9,
                backoff_ms: BACKOFF_CAP_MS,
                credential_expired: false,
            };
            assert_eq!(class(&error, api, &everything), None, "{error:?}");
        }
    }

    #[test]
    fn every_http_class_makes_a_valid_event() {
        for class in [
            ErrorClass::Http401,
            ErrorClass::Http403,
            ErrorClass::Http404,
            ErrorClass::Http410,
            ErrorClass::Http429,
            ErrorClass::Http5xx,
        ] {
            let event = Breakage::Http {
                surface: "openai_chatgpt.wham_usage",
                class,
            }
            .event(LimitSource::ProviderApi, None)
            .expect("valid");
            assert_eq!(event.variant(), UNKNOWN_VARIANT);
            assert!(event.changed_fields().is_empty());
        }
    }

    #[test]
    fn the_limiter_bounds_each_kind_and_the_hour() {
        let event = |class| {
            Breakage::Http {
                surface: "anthropic.oauth_usage",
                class,
            }
            .event(LimitSource::ProviderApi, None)
            .expect("valid")
        };
        let mut limiter = ReportLimiter::new();
        let hour = 3_600_000;
        let repeated = event(ErrorClass::Http404);
        let admitted = (0..25).filter(|_| limiter.admit(&repeated, hour)).count();
        assert_eq!(admitted, MAX_EVENTS_PER_KEY_PER_HOUR as usize);
        assert_eq!(limiter.refused(), 15);
        // Another kind is counted on its own.
        assert!(limiter.admit(&event(ErrorClass::Http410), hour + 1));
        // A new hour starts over.
        assert!(limiter.admit(&repeated, 2 * hour));
    }

    #[test]
    fn the_limiter_bounds_all_kinds_together() {
        // 30 distinct events (five surfaces, six classes), each offered three
        // times: no kind reaches its own bound, so only the hourly total
        // stops them.
        let mut events = Vec::new();
        for surface in [
            "anthropic.oauth_usage",
            "openai_chatgpt.wham_usage",
            "google_code_assist.retrieve_user_quota",
            "github_copilot.copilot_internal_user",
            "openrouter.key",
        ] {
            for class in [
                ErrorClass::Http401,
                ErrorClass::Http403,
                ErrorClass::Http404,
                ErrorClass::Http410,
                ErrorClass::Http429,
                ErrorClass::Http5xx,
            ] {
                events.push(
                    Breakage::Http { surface, class }
                        .event(LimitSource::ProviderApi, None)
                        .expect("valid"),
                );
            }
        }
        let mut limiter = ReportLimiter::new();
        let hour = 3_600_000;
        let mut admitted = 0;
        for _ in 0..3 {
            for event in &events {
                if limiter.admit(event, hour) {
                    admitted += 1;
                }
            }
        }
        assert_eq!(admitted, MAX_EVENTS_PER_HOUR as usize);
        assert_eq!(limiter.refused(), (3 * events.len() - admitted) as u64);
    }

    #[test]
    fn anchored_details_name_the_anchor_only_when_the_parser_names_nothing() {
        let anchor = FieldPath::root().push_key("usage_meter");
        let missing = VariantError::Parse {
            variant: "claude_dom_meters_v1",
            class: FieldClass::MissingField,
            field: None,
        };
        let detail = DriftDetail::of_anchored(&missing, ClassMapping::Dom, anchor.clone());
        assert_eq!(detail.error_class, ErrorClass::DomElementMissing);
        assert_eq!(detail.changed_fields.len(), 1);
        assert_eq!(detail.changed_fields[0].path().as_string(), "usage_meter");
        let unknown = DriftDetail::of_anchored(
            &VariantError::UnknownVariant {
                matched: vec!["a", "b"],
            },
            ClassMapping::Dom,
            anchor,
        );
        assert_eq!(unknown, DriftDetail::unknown_variant());
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser collector's pages (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 4: browser pages"; milestone AL13 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! The daemon's browser collector (`ah-cli`) runs `ah browser run-script`
//! on the account's Agent Harbor browser profile with the usage runtime
//! (`crates/ah-cli/src/browser_usage_runtime.js`), whose `capture()` loads
//! the provider's usage page and answers a [`PageCapture`]: signed out,
//! throttled, the JSON the web app itself loads (fetched from the page with
//! the page's own session), or, when that route is not there, the page's
//! usage meters as logical elements (the DOM fallback). The runtime reads no
//! value; this module does, through [`crate::variants`]: each page surface
//! declares its known variants, the JSON route and the DOM fallback being
//! variants of their own, exactly one must recognise the capture, and its
//! strict parse yields every window or none.
//!
//! Errors carry the surface, the variant id and a field class only, never a
//! page value or text. The windows' `source_detail` is the route's path
//! template, never a URL with an account identifier in it.
//!
//! The endpoints behind the pages are **unconfirmed** in the spec's provider
//! table (marked *U*): the JSON shapes here are the ones the providers' own
//! usage endpoints serve where those are confirmed (claude.ai's usage JSON
//! has the layout of the OAuth usage endpoint, chatgpt.com's is
//! `/backend-api/wham/usage` itself), and the community-reported ones for
//! Cursor and Grok. Each is one variant, so a shape the live step finds
//! different is one added variant, never a guessed reading.

use ah_breakage_report::{ChangedField, Expected, FieldPath, Observed};
use ah_domain_types::model_defaults::identifiers;
use serde::Deserialize;
use serde_json::Value;

use crate::bodies::{BodyWindow, UsageEndpoint, read_usage_value};
use crate::breakage::{ClassMapping, DriftDetail};
use crate::five_hour_limit::{FiveHourSignal, FiveHourVerdict};
use crate::headers::{ObservedAccount, parse_reset_time_ms, status_from_used_percent};
use crate::model::{
    FIVE_HOURS_SECONDS, LimitProvider, LimitSource, ObservationId, ResetBasis, SEVEN_DAYS_SECONDS,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use crate::variants::{FieldClass, ParseFailure, Variant, VariantError, read_variant};

/// The largest used percentage a page may state (as for the usage bodies).
const PAGE_USED_PERCENT_MAX: f64 = crate::bodies::BODY_USED_PERCENT_MAX;

/// One day, the length of a `daily` window.
const DAY_SECONDS: i64 = 86_400;

/// Thirty days: a `monthly` window named by its words alone (its reset is
/// the page's own).
const MONTH_SECONDS: i64 = 2_592_000;

/// A provider site the browser collector reads. The names are the `ah
/// browser run-script --service` names, which are also the chat-history
/// backfill's provider names for the two sites it sweeps (`claude`,
/// `chatgpt`), so the shared throttle row is the backfill's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BrowserService {
    /// claude.ai Settings > Usage.
    Claude,
    /// chatgpt.com's Codex usage settings.
    Chatgpt,
    /// cursor.com's dashboard.
    Cursor,
    /// grok.com.
    Grok,
}

impl BrowserService {
    /// Every service, in a stable order.
    pub const ALL: &'static [BrowserService] = &[
        BrowserService::Claude,
        BrowserService::Chatgpt,
        BrowserService::Cursor,
        BrowserService::Grok,
    ];

    /// The `--service` name, and the throttle row's provider name.
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserService::Claude => "claude",
            BrowserService::Chatgpt => "chatgpt",
            BrowserService::Cursor => "cursor",
            BrowserService::Grok => "grok",
        }
    }

    /// The service whose page shows the limits of `limit_provider`, if any.
    /// Gemini has none (milestone AL12b removed it), nor do the API-key
    /// providers.
    pub fn for_limit_provider(limit_provider: LimitProvider) -> Option<BrowserService> {
        match limit_provider {
            LimitProvider::Anthropic => Some(BrowserService::Claude),
            LimitProvider::OpenAiChatgpt => Some(BrowserService::Chatgpt),
            LimitProvider::Cursor => Some(BrowserService::Cursor),
            LimitProvider::Xai => Some(BrowserService::Grok),
            _ => None,
        }
    }

    /// The limit provider whose limits the page shows (the breakage
    /// registry's provider of [`BrowserService::surface`]).
    pub fn limit_provider(self) -> LimitProvider {
        match self {
            BrowserService::Claude => LimitProvider::Anthropic,
            BrowserService::Chatgpt => LimitProvider::OpenAiChatgpt,
            BrowserService::Cursor => LimitProvider::Cursor,
            BrowserService::Grok => LimitProvider::Xai,
        }
    }

    /// Every variant id of the page surface, in declaration order: the ids
    /// `ah_breakage_report::registry` lists for [`BrowserService::surface`]
    /// (milestone AL24).
    pub fn variant_ids(self) -> Vec<&'static str> {
        self.variants().iter().map(|variant| variant.id).collect()
    }

    /// The page surface's id (the breakage registry's naming,
    /// `<provider>.<surface>`; registered with its variants by AL24).
    pub fn surface(self) -> &'static str {
        match self {
            BrowserService::Claude => "anthropic.claude_ai_usage_page",
            BrowserService::Chatgpt => "openai_chatgpt.usage_page",
            BrowserService::Cursor => "cursor.dashboard_usage_page",
            BrowserService::Grok => "xai.grok_rate_limits",
        }
    }

    /// The `source_detail` of a window read through `route`: the route's
    /// path template.
    pub fn source_detail(self, route: PageRoute) -> &'static str {
        match (self, route) {
            (BrowserService::Claude, PageRoute::Json) => "/api/organizations/{org}/usage",
            (BrowserService::Claude, PageRoute::Dom) => "/settings/usage",
            (BrowserService::Chatgpt, PageRoute::Json) => "/backend-api/wham/usage",
            (BrowserService::Chatgpt, PageRoute::Dom) => "/codex/settings/usage",
            (BrowserService::Cursor, PageRoute::Json) => "/api/usage",
            (BrowserService::Cursor, PageRoute::Dom) => "/dashboard",
            (BrowserService::Grok, _) => "/rest/rate-limits",
        }
    }

    /// The variants of this service's page, the DOM fallback among them. A
    /// list per call rather than a `static`, because a variant's input
    /// borrows the capture it reads.
    pub fn variants<'a>(self) -> Vec<PageVariant<'a>> {
        match self {
            BrowserService::Claude => vec![
                // claude.ai's usage JSON (`/api/organizations/{org}/usage`,
                // the request the Settings > Usage page makes; *U*): the
                // layout of the OAuth usage endpoint, `five_hour` /
                // `seven_day` / `seven_day_<model>` members of
                // `{utilization, resets_at}`.
                Variant {
                    id: "claude_json_v1",
                    recognise: claude_json_recognise,
                    parse: claude_json_parse,
                },
                // Milestone AL50 (*U*): the same JSON with neither
                // `five_hour` nor `seven_day`, its windows in `limits[]`
                // only (the body variant `v2`). An empty `limits[]` is "no
                // subscription windows", a successful read with no window.
                Variant {
                    id: "claude_json_v2",
                    recognise: claude_json_v2_recognise,
                    parse: claude_json_v2_parse,
                },
                Variant {
                    id: "claude_dom_meters_v1",
                    recognise: dom_meters_recognise,
                    parse: claude_dom_parse,
                },
            ],
            BrowserService::Chatgpt => vec![
                // chatgpt.com's `/backend-api/wham/usage`, fetched from the
                // page with the session's access token: the payload Codex
                // reads (`RateLimitStatusPayload`).
                Variant {
                    id: "chatgpt_json_v1",
                    recognise: chatgpt_json_recognise,
                    parse: chatgpt_json_parse,
                },
                Variant {
                    id: "chatgpt_dom_meters_v1",
                    recognise: dom_meters_recognise,
                    parse: plain_dom_parse,
                },
            ],
            BrowserService::Cursor => vec![
                // cursor.com `/api/usage?user=<id>` (*U*, community notes):
                // one member per model, `{numRequests, maxRequestUsage, …}`,
                // and `startOfMonth`, the billing cycle's start.
                Variant {
                    id: "cursor_json_v1",
                    recognise: cursor_json_recognise,
                    parse: cursor_json_parse,
                },
                Variant {
                    id: "cursor_dom_meters_v1",
                    recognise: dom_meters_recognise,
                    parse: cursor_dom_parse,
                },
            ],
            // grok.com `POST /rest/rate-limits` (*U*, named only by community
            // browser extensions): `{windowSizeSeconds, remainingQueries,
            // totalQueries}`. Grok has no DOM fallback.
            BrowserService::Grok => vec![Variant {
                id: "grok_json_v1",
                recognise: grok_json_recognise,
                parse: grok_json_parse,
            }],
        }
    }
}

/// One variant of a page surface.
pub type PageVariant<'a> = Variant<PageReading<'a>, Vec<PageWindow>, ParseFailure>;

/// How a page was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageRoute {
    /// The JSON the web app loads, fetched from the page.
    Json,
    /// The page's usage meters.
    Dom,
}

/// What the usage runtime's `capture()` answered (its JSON form). The
/// runtime decides only what it can see without reading a value: where the
/// page landed, the HTTP status of its fetches, whether the JSON route
/// exists.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PageCapture {
    /// The page redirected to a login page, or shows a login form; nothing
    /// was typed or clicked.
    SignedOut {
        /// Which marker said so (a fixed name: `login_path`, `login_form`,
        /// `json_401`).
        #[serde(default)]
        marker: Option<String>,
    },
    /// The provider throttled the page or its JSON (a 429, or the page's
    /// rate-limit status).
    Throttled {
        /// The `Retry-After` the provider sent, as sent (seconds or an
        /// HTTP-date; `crate::parse_retry_after` reads it against the
        /// collector's clock), when it sent one.
        #[serde(default)]
        retry_after: Option<String>,
    },
    /// The JSON route answered.
    Json {
        /// The body.
        body: Value,
    },
    /// The JSON route is not there; the page's usage meters.
    Dom {
        /// The meters.
        meters: Vec<DomMeter>,
    },
    /// The service has no JSON route and no DOM fallback that answered: no
    /// limit source (Grok without `/rest/rate-limits`).
    NoSource,
    /// The JSON route answered a shape the runtime's request plan does not
    /// know (a lookup without the member the plan takes from it). Never
    /// followed by the DOM fallback: the collector reports it as drift with
    /// `unknown_variant` and records no window (milestone AL24).
    UnknownVariant,
    /// The page or its JSON failed on the way.
    Transport {
        /// A fixed code (`status_5xx`, `status_other`, `navigation`).
        code: String,
    },
}

/// One usage meter of a page, as the runtime found it: the logical element's
/// anchors (`role="progressbar"`, `progress`, `data-testid="usage-meter"`),
/// unread. Values are kept as the page gave them (a number or its text).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct DomMeter {
    /// The meter's accessible name or model attribute.
    #[serde(default)]
    pub label: Option<String>,
    /// The used amount (`aria-valuenow`, `value`, `data-messages-used`).
    #[serde(default)]
    pub used: Option<Value>,
    /// The limit (`aria-valuemax`, `max`, `data-messages-limit`).
    #[serde(default)]
    pub limit: Option<Value>,
    /// The window length in seconds, when the page states it.
    #[serde(default)]
    pub window_seconds: Option<Value>,
    /// The reset time (`time[datetime]` inside the meter).
    #[serde(default)]
    pub reset_at: Option<String>,
    /// The meter's text, for its window length when no attribute states it.
    #[serde(default)]
    pub text: Option<String>,
}

/// A capture's reading for the variants: the JSON route's body or the DOM
/// meters.
#[derive(Debug, Clone, Copy)]
pub enum PageReading<'a> {
    /// The JSON route's body, and the observing clock (Unix milliseconds)
    /// that a relative reset in it is anchored to.
    Json {
        /// The body.
        body: &'a Value,
        /// When it was read.
        now_ms: i64,
    },
    /// The DOM meters.
    Dom(&'a [DomMeter]),
}

/// One window read from a page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageWindow {
    /// The route it was read through.
    pub route: PageRoute,
    /// The window's period.
    pub window_kind: WindowKind,
    /// `""` for the account-wide window.
    pub scope: String,
    /// The provider's name for the window.
    pub label: Option<String>,
    /// Used share, 0-100 (above 100 while exceeded).
    pub used_percent: Option<f64>,
    /// Used amount in `unit`.
    pub used: Option<f64>,
    /// The limit in `unit`.
    pub limit_value: Option<f64>,
    /// `requests`, …
    pub unit: Option<String>,
    /// The window's state.
    pub status: WindowStatus,
    /// Absolute reset time, Unix milliseconds.
    pub reset_at_ms: Option<i64>,
    /// Whether `reset_at_ms` was given absolutely or converted from a
    /// relative "resets in" value with the observing clock.
    pub reset_basis: ResetBasis,
    /// The window length in seconds, when known.
    pub window_seconds: Option<i64>,
}

impl PageWindow {
    fn from_body(window: BodyWindow) -> Self {
        Self {
            route: PageRoute::Json,
            window_kind: window.window_kind,
            scope: window.scope,
            label: window.label,
            used_percent: window.used_percent,
            used: window.used,
            limit_value: window.limit_value,
            unit: window.unit,
            status: window.status,
            reset_at_ms: window.reset_at_ms,
            reset_basis: window.reset_basis,
            window_seconds: window.window_seconds,
        }
    }

    /// The observation of this window for `account`, read from `service`'s
    /// page by `device_id` at `observed_at_ms` (source `browser_page`).
    pub fn into_observation(
        self,
        service: BrowserService,
        account: &ObservedAccount,
        device_id: &str,
        observed_at_ms: i64,
    ) -> WindowObservation {
        WindowObservation {
            values: WindowValues {
                account_id: account.account_id.clone(),
                agent: account.agent.clone(),
                limit_provider: account.limit_provider,
                window_kind: self.window_kind,
                scope: self.scope,
                label: self.label,
                used_percent: self.used_percent,
                used: self.used,
                limit_value: self.limit_value,
                unit: self.unit,
                status: self.status,
                reset_at_ms: self.reset_at_ms,
                window_seconds: self.window_seconds,
                observed_at_ms,
                source: LimitSource::BrowserPage,
                source_detail: Some(service.source_detail(self.route).to_string()),
                device_id: device_id.to_string(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: self.reset_basis,
        }
    }
}

/// Why a page yielded no windows: identifiers only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the {surface} page did not read ({error})")]
pub struct PageDrift {
    /// [`BrowserService::surface`].
    pub surface: &'static str,
    /// The variant error (`unknown_variant`, or a field class and the id).
    pub error: VariantError,
    /// How the page was read: the in-page JSON or the DOM fallback.
    pub route: PageRoute,
}

impl PageDrift {
    /// The drift as a breakage report describes it (milestone AL22): a DOM
    /// failure is `dom_element_missing` or `dom_value_unparseable` and names
    /// the meter member (`usage_meter.used`); a JSON failure is a field
    /// class naming the expected member; a failure that names no member
    /// names the route's logical field (`usage_meter`, `usage_json`).
    pub fn detail(&self) -> DriftDetail {
        let (mapping, anchor) = match self.route {
            PageRoute::Dom => (ClassMapping::Dom, DOM_METER_FIELD),
            PageRoute::Json => (ClassMapping::Document, PAGE_JSON_FIELD),
        };
        DriftDetail::of_anchored(&self.error, mapping, FieldPath::root().push_key(anchor))
    }
}

/// Read `reading` of `service`'s page through its variants (module docs):
/// the recognised variant's id and every window, or a [`PageDrift`] and no
/// window at all.
pub fn read_page(
    service: BrowserService,
    reading: PageReading<'_>,
) -> Result<(&'static str, Vec<PageWindow>), PageDrift> {
    let route = match reading {
        PageReading::Json { .. } => PageRoute::Json,
        PageReading::Dom(_) => PageRoute::Dom,
    };
    read_variant(&service.variants(), &reading).map_err(|error| PageDrift {
        surface: service.surface(),
        error,
        route,
    })
}

/// The ids of every variant of `service` that recognises `reading`, in list
/// order (tests prove each fixture matches exactly one).
pub fn matching_page_variants(
    service: BrowserService,
    reading: PageReading<'_>,
) -> Vec<&'static str> {
    crate::variants::matching_variants(&service.variants(), &reading)
}

// --- Recognisers: anchors only, never a value. ---

fn json_object<'a>(reading: &PageReading<'a>) -> Option<&'a serde_json::Map<String, Value>> {
    match reading {
        PageReading::Json {
            body: Value::Object(members),
            ..
        } => Some(members),
        _ => None,
    }
}

fn claude_json_recognise(reading: &PageReading<'_>) -> bool {
    json_object(reading).is_some_and(|members| {
        members.contains_key("five_hour") || members.contains_key("seven_day")
    })
}

/// `claude_json_v2` (milestone AL50): the anchors of the body variant `v2`,
/// neither `five_hour` nor `seven_day` and a `limits` array, so that a
/// capture matches exactly one of `claude_json_v1` and `claude_json_v2`.
fn claude_json_v2_recognise(reading: &PageReading<'_>) -> bool {
    json_object(reading).is_some_and(|members| {
        !members.contains_key("five_hour")
            && !members.contains_key("seven_day")
            && members.get("limits").is_some_and(Value::is_array)
    })
}

fn chatgpt_json_recognise(reading: &PageReading<'_>) -> bool {
    json_object(reading).is_some_and(|members| {
        members.contains_key("plan_type") && members.contains_key("rate_limit")
    })
}

fn cursor_json_recognise(reading: &PageReading<'_>) -> bool {
    json_object(reading).is_some_and(|members| {
        members.contains_key("startOfMonth")
            && members.values().any(|member| {
                member.as_object().is_some_and(|model| model.contains_key("numRequests"))
            })
    })
}

fn grok_json_recognise(reading: &PageReading<'_>) -> bool {
    json_object(reading).is_some_and(|members| {
        members.contains_key("windowSizeSeconds")
            && (members.contains_key("remainingQueries") || members.contains_key("totalQueries"))
    })
}

/// The DOM fallback's anchors: at least one meter, and every meter has a
/// used value and a label or a stated window length to name it by.
fn dom_meters_recognise(reading: &PageReading<'_>) -> bool {
    match reading {
        PageReading::Dom(meters) => {
            !meters.is_empty()
                && meters.iter().all(|meter| {
                    meter.used.is_some()
                        && (meter.label.is_some() || meter.window_seconds.is_some())
                })
        }
        PageReading::Json { .. } => false,
    }
}

// --- Parsers: strict, every window or none. ---

/// A page parse failure: its class, and the collector's own logical field
/// that failed (milestone AL22; spec § Field paths: for `browser_page` a path
/// names the collector's logical field, never a selector or page text).
type PageField<T> = Result<T, ParseFailure>;

/// A failure at the logical field `path`, where `expected` was wanted and
/// `observed` found.
fn page_failure(
    class: FieldClass,
    path: FieldPath,
    expected: Expected,
    observed: Observed,
) -> ParseFailure {
    ParseFailure {
        class,
        field: Some(ChangedField::expected(path, expected).observed(observed)),
    }
}

/// The JSON type of a page member, as a report observes it.
fn observed_json(value: Option<&Value>) -> Observed {
    match value {
        None => Observed::Missing,
        Some(Value::Null) => Observed::Null,
        Some(Value::Bool(_)) => Observed::Bool,
        Some(Value::Number(_)) => Observed::Number,
        Some(Value::String(_)) => Observed::String,
        Some(Value::Array(_)) => Observed::Array,
        Some(Value::Object(_)) => Observed::Object,
    }
}

/// The logical field of a DOM meter's member: `usage_meter.<member>`.
fn meter_field(member: &'static str) -> FieldPath {
    FieldPath::root().push_key(DOM_METER_FIELD).push_key(member)
}

/// The logical field a page's DOM fallback reads (spec § Field paths, the
/// example `usage_meter.used`).
pub const DOM_METER_FIELD: &str = "usage_meter";

/// The logical field of a page's in-page JSON as a whole, named when a
/// failure there names no member.
pub const PAGE_JSON_FIELD: &str = "usage_json";

/// Read the in-page JSON through `endpoint`'s body variants: the page's
/// usage JSON has that endpoint's layout. A field class of the body's parse
/// is the page's, and so is the member it names; a body the endpoint's
/// variants do not recognise (this page variant's anchors matched, the
/// body's did not) is a type mismatch of the page's JSON.
fn json_body_parse(
    endpoint: UsageEndpoint,
    reading: &PageReading<'_>,
) -> PageField<Vec<PageWindow>> {
    Ok(non_empty(json_body_windows(endpoint, reading)?)?)
}

/// [`json_body_parse`] without its [`non_empty`] rule: every window of the
/// in-page JSON, none at all included.
fn json_body_windows(
    endpoint: UsageEndpoint,
    reading: &PageReading<'_>,
) -> PageField<Vec<PageWindow>> {
    let PageReading::Json { body, now_ms } = reading else {
        return Err(FieldClass::MissingField.into());
    };
    let (_, windows) = read_usage_value(endpoint, body, *now_ms).map_err(|error| match error {
        VariantError::Parse { class, field, .. } => ParseFailure { class, field },
        VariantError::UnknownVariant { .. } => FieldClass::TypeMismatch.into(),
    })?;
    Ok(windows.into_iter().map(PageWindow::from_body).collect())
}

fn claude_json_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    json_body_parse(UsageEndpoint::AnthropicOauthUsage, reading)
}

/// `claude_json_v2` (milestone AL50): the body variant `v2`'s reading, with
/// no window a successful read ("no subscription windows": the spec relaxes
/// [`non_empty`] for this variant only). The collector then records no row
/// and no marker, and the account's earlier rows stay.
fn claude_json_v2_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    json_body_windows(UsageEndpoint::AnthropicOauthUsage, reading)
}

fn chatgpt_json_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    // A reset is absolute (`reset_at`) or relative to the response
    // (`reset_after_seconds`, used only when `reset_at` is absent, as Codex
    // does), anchored to the clock the page was read at.
    json_body_parse(UsageEndpoint::ChatgptWhamUsage, reading)
}

fn cursor_json_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    let members = json_object(reading).ok_or(FieldClass::TypeMismatch)?;
    let at = |key: &'static str| FieldPath::root().push_key(key);
    // A model member's key is the provider's (a model name): `*`.
    let model_at = |key: &'static str| FieldPath::root().push_dynamic().push_key(key);
    let start = match members.get("startOfMonth") {
        None => {
            return Err(page_failure(
                FieldClass::MissingField,
                at("startOfMonth"),
                Expected::String,
                Observed::Missing,
            ));
        }
        Some(Value::String(start)) => start.as_str(),
        Some(other) => {
            return Err(page_failure(
                FieldClass::TypeMismatch,
                at("startOfMonth"),
                Expected::String,
                observed_json(Some(other)),
            ));
        }
    };
    let reset_at_ms = one_month_after(start).ok_or_else(|| {
        page_failure(
            FieldClass::TypeMismatch,
            at("startOfMonth"),
            Expected::String,
            Observed::Unparseable,
        )
    })?;
    let mut models: Vec<(&String, &serde_json::Map<String, Value>)> = members
        .iter()
        .filter_map(|(name, member)| member.as_object().map(|model| (name, model)))
        .filter(|(_, model)| model.contains_key("numRequests"))
        .collect();
    models.sort_by(|a, b| a.0.cmp(b.0));
    let mut windows = Vec::with_capacity(models.len());
    for (name, model) in models {
        let used = finite_number(model.get("numRequests")).ok_or_else(|| {
            page_failure(
                FieldClass::TypeMismatch,
                model_at("numRequests"),
                Expected::Number,
                observed_json(model.get("numRequests")),
            )
        })?;
        // `maxRequestUsage` is null for a model without a request cap.
        let limit = match model.get("maxRequestUsage") {
            None | Some(Value::Null) => None,
            Some(value) => Some(finite_number(Some(value)).ok_or_else(|| {
                page_failure(
                    FieldClass::TypeMismatch,
                    model_at("maxRequestUsage"),
                    Expected::Number,
                    observed_json(Some(value)),
                )
            })?),
        };
        let out_of_range = |key| {
            page_failure(
                FieldClass::OutOfRange,
                model_at(key),
                Expected::Number,
                Observed::OutOfRange,
            )
        };
        if used < 0.0 {
            return Err(out_of_range("numRequests"));
        }
        if limit.is_some_and(|limit| limit < 0.0) {
            return Err(out_of_range("maxRequestUsage"));
        }
        let used_percent = limit.filter(|limit| *limit > 0.0).map(|limit| used / limit * 100.0);
        let scope = crate::bodies::scope_from_display_name(name);
        if scope.is_empty() {
            // The model's key is no name: the page names the member `*`.
            return Err(page_failure(
                FieldClass::TypeMismatch,
                FieldPath::root().push_dynamic(),
                Expected::Object,
                Observed::Unparseable,
            ));
        }
        windows.push(PageWindow {
            route: PageRoute::Json,
            window_kind: WindowKind::Monthly,
            scope,
            label: Some(name.clone()),
            used_percent,
            used: Some(used),
            limit_value: limit,
            unit: Some("requests".to_string()),
            status: status_from_used_percent(used_percent),
            reset_at_ms: Some(reset_at_ms),
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        });
    }
    Ok(non_empty(windows)?)
}

fn grok_json_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    let members = json_object(reading).ok_or(FieldClass::TypeMismatch)?;
    let at = |key: &'static str| FieldPath::root().push_key(key);
    let mismatch = |key: &'static str| {
        page_failure(
            FieldClass::TypeMismatch,
            at(key),
            Expected::Number,
            observed_json(members.get(key)),
        )
    };
    let out_of_range = |key: &'static str| {
        page_failure(
            FieldClass::OutOfRange,
            at(key),
            Expected::Number,
            Observed::OutOfRange,
        )
    };
    let seconds = finite_number(members.get("windowSizeSeconds"))
        .ok_or_else(|| mismatch("windowSizeSeconds"))?;
    if seconds <= 0.0 || seconds.fract() != 0.0 {
        return Err(out_of_range("windowSizeSeconds"));
    }
    let seconds = seconds as i64;
    let total =
        optional_number(members.get("totalQueries")).map_err(|_| mismatch("totalQueries"))?;
    let remaining = optional_number(members.get("remainingQueries"))
        .map_err(|_| mismatch("remainingQueries"))?;
    // One extension reports that grok.com stopped returning remaining
    // counts: a window without both is no reading, not a guess.
    let (total, remaining) = match (total, remaining) {
        (Some(total), Some(remaining)) => (total, remaining),
        (None, _) => {
            return Err(page_failure(
                FieldClass::MissingField,
                at("totalQueries"),
                Expected::Number,
                observed_json(members.get("totalQueries")),
            ));
        }
        (_, None) => {
            return Err(page_failure(
                FieldClass::MissingField,
                at("remainingQueries"),
                Expected::Number,
                observed_json(members.get("remainingQueries")),
            ));
        }
    };
    if total < 0.0 {
        return Err(out_of_range("totalQueries"));
    }
    if remaining < 0.0 || remaining > total {
        return Err(out_of_range("remainingQueries"));
    }
    let used = total - remaining;
    let used_percent = (total > 0.0).then(|| used / total * 100.0);
    Ok(vec![PageWindow {
        route: PageRoute::Json,
        window_kind: kind_for_seconds(seconds),
        scope: String::new(),
        label: Some("rate_limits".to_string()),
        used_percent,
        used: Some(used),
        limit_value: Some(total),
        unit: Some("requests".to_string()),
        status: if remaining == 0.0 {
            WindowStatus::Limited
        } else {
            status_from_used_percent(used_percent)
        },
        reset_at_ms: None,
        reset_basis: ResetBasis::Absolute,
        window_seconds: Some(seconds),
    }])
}

fn claude_dom_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    let mut windows = dom_parse(reading, claude_meter_scope)?;
    if let Some(verdict) = claude_page_five_hour_verdict(&windows) {
        windows.push(PageWindow {
            route: PageRoute::Dom,
            window_kind: WindowKind::Other,
            scope: FiveHourSignal::UsagePage.scope().to_string(),
            label: Some(verdict.as_str().to_string()),
            used_percent: None,
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: None,
            reset_basis: ResetBasis::Absolute,
            window_seconds: None,
        });
    }
    Ok(windows)
}

/// What the claude.ai Settings > Usage page's meters say about the account's
/// 5-hour limit (milestone AL48; spec § "Accounts with no 5-hour limit",
/// signal (b)): the "Current session" bar (a meter of the 5-hour length, the
/// account-wide `rolling_5h` window) is **present**: the account is still
/// 5-hour limited. No such meter while the page drew an account-wide weekly
/// meter is **absent**: per the provider's announcement, a verified account.
/// Anything else is no evidence: only per-model meters, or a meter of a
/// length no kind names (`other`), which could be the session bar drawn with
/// another length, so the page cannot be said to lack it.
fn claude_page_five_hour_verdict(windows: &[PageWindow]) -> Option<FiveHourVerdict> {
    let account_wide = |kind| {
        windows
            .iter()
            .any(|window| window.window_kind == kind && window.scope.is_empty())
    };
    if account_wide(WindowKind::Rolling5h) {
        Some(FiveHourVerdict::Present)
    } else if account_wide(WindowKind::Weekly)
        && !windows.iter().any(|window| window.window_kind == WindowKind::Other)
    {
        Some(FiveHourVerdict::Absent)
    } else {
        None
    }
}

fn plain_dom_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    dom_parse(reading, |_| String::new())
}

/// A Cursor meter is one model's monthly requests: the model is its scope,
/// spelled as the JSON route's is (`gpt-4` is `gpt_4`).
fn cursor_dom_parse(reading: &PageReading<'_>) -> PageField<Vec<PageWindow>> {
    dom_parse(reading, crate::bodies::scope_from_display_name)
}

/// The scope of a Claude meter: `""` for an account-wide window, else the
/// model family a per-model meter is limited to (spec § Window kinds and
/// scopes: `opus`, `sonnet`).
fn claude_meter_scope(label: &str) -> String {
    let lowered = label.to_ascii_lowercase();
    if lowered.contains(identifiers::OPUS) {
        identifiers::OPUS.to_string()
    } else if lowered.contains(identifiers::SONNET) {
        identifiers::SONNET.to_string()
    } else {
        String::new()
    }
}

/// Every meter is its own window, never summed with another (spec § Window
/// kinds and scopes; milestone AL9). A failure names the meter member that
/// failed (`usage_meter.used`, …), never its text.
fn dom_parse(
    reading: &PageReading<'_>,
    scope_of: fn(&str) -> String,
) -> PageField<Vec<PageWindow>> {
    let PageReading::Dom(meters) = reading else {
        return Err(FieldClass::MissingField.into());
    };
    let unreadable = |member| {
        page_failure(
            FieldClass::TypeMismatch,
            meter_field(member),
            Expected::Number,
            Observed::Unparseable,
        )
    };
    let out_of_range = |member| {
        page_failure(
            FieldClass::OutOfRange,
            meter_field(member),
            Expected::Number,
            Observed::OutOfRange,
        )
    };
    let mut windows: Vec<PageWindow> = Vec::with_capacity(meters.len());
    for meter in meters.iter() {
        let used = loose_number(meter.used.as_ref()).ok_or_else(|| unreadable("used"))?;
        let limit = match meter.limit.as_ref() {
            None | Some(Value::Null) => None,
            value => Some(loose_number(value).ok_or_else(|| unreadable("limit"))?),
        };
        let seconds = match meter.window_seconds.as_ref() {
            None | Some(Value::Null) => None,
            value => Some(loose_number(value).ok_or_else(|| unreadable("window_seconds"))?),
        }
        .map(|seconds| seconds as i64)
        .or_else(|| window_seconds_from_text(meter.label.as_deref()))
        .or_else(|| window_seconds_from_text(meter.text.as_deref()))
        .ok_or_else(|| {
            page_failure(
                FieldClass::MissingField,
                meter_field("window_seconds"),
                Expected::Number,
                Observed::Missing,
            )
        })?;
        if used < 0.0 {
            return Err(out_of_range("used"));
        }
        if seconds <= 0 {
            return Err(out_of_range("window_seconds"));
        }
        if limit.is_some_and(|limit| limit <= 0.0) {
            return Err(out_of_range("limit"));
        }
        // Without a limit a meter states no share; a meter whose limit is
        // 100 states a percentage directly.
        let used_percent = limit.map(|limit| used / limit * 100.0);
        if used_percent.is_some_and(|percent| percent > PAGE_USED_PERCENT_MAX) {
            return Err(out_of_range("used"));
        }
        let reset_at_ms = match meter.reset_at.as_deref() {
            None => None,
            Some(raw) => Some(parse_reset_time_ms(raw).ok_or_else(|| {
                page_failure(
                    FieldClass::TypeMismatch,
                    meter_field("reset_at"),
                    Expected::String,
                    Observed::Unparseable,
                )
            })?),
        };
        let label = meter.label.clone();
        let scope = label.as_deref().map(scope_of).unwrap_or_default();
        let kind = kind_for_seconds(seconds);
        if windows.iter().any(|window| window.window_kind == kind && window.scope == scope) {
            // Two meters naming one window: which one is the window is a
            // guess, so the page does not read.
            return Err(page_failure(
                FieldClass::TypeMismatch,
                meter_field("label"),
                Expected::String,
                Observed::UnknownValue,
            ));
        }
        windows.push(PageWindow {
            route: PageRoute::Dom,
            window_kind: kind,
            scope,
            label,
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status: status_from_used_percent(used_percent),
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds: Some(seconds),
        });
    }
    Ok(non_empty(windows)?)
}

fn non_empty(windows: Vec<PageWindow>) -> Result<Vec<PageWindow>, FieldClass> {
    if windows.is_empty() {
        Err(FieldClass::MissingField)
    } else {
        Ok(windows)
    }
}

/// The kind of a window `seconds` long: the spec's kinds by length, else
/// `other` (the window length is kept beside it).
pub fn kind_for_seconds(seconds: i64) -> WindowKind {
    match seconds {
        60 => WindowKind::PerMinute,
        FIVE_HOURS_SECONDS => WindowKind::Rolling5h,
        DAY_SECONDS => WindowKind::Daily,
        SEVEN_DAYS_SECONDS => WindowKind::Weekly,
        2_419_200..=2_678_400 => WindowKind::Monthly,
        _ => WindowKind::Other,
    }
}

/// A window length named in a meter's text: `5 hours`, `5-hour`, `weekly`,
/// `daily`, `monthly`. Reads the page's words, so only a parser calls it.
fn window_seconds_from_text(text: Option<&str>) -> Option<i64> {
    let text = text?.to_ascii_lowercase();
    let words: Vec<&str> = text
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.')
        .filter(|w| !w.is_empty())
        .collect();
    for pair in words.windows(2) {
        let Ok(amount) = pair[0].parse::<f64>() else {
            continue;
        };
        let unit = pair[1].trim_end_matches('s');
        let multiplier = match unit {
            "second" => 1,
            "minute" => 60,
            "hour" => 3_600,
            "day" => DAY_SECONDS,
            "week" => SEVEN_DAYS_SECONDS,
            _ => continue,
        };
        if amount.is_finite() && amount > 0.0 {
            return Some((amount * multiplier as f64) as i64);
        }
    }
    if words.contains(&"weekly") || words.contains(&"week") {
        return Some(SEVEN_DAYS_SECONDS);
    }
    if words.contains(&"daily") {
        return Some(DAY_SECONDS);
    }
    if words.contains(&"monthly") || words.contains(&"month") {
        return Some(MONTH_SECONDS);
    }
    None
}

/// A JSON number, finite.
fn finite_number(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|number| number.is_finite())
}

/// An optional JSON number: absent or `null` is `None`, another type a
/// mismatch.
fn optional_number(value: Option<&Value>) -> Result<Option<f64>, FieldClass> {
    match value {
        None | Some(Value::Null) => Ok(None),
        some => finite_number(some).map(Some).ok_or(FieldClass::TypeMismatch),
    }
}

/// A number a page attribute states: a JSON number, or text that is one
/// number (thousands separators allowed).
fn loose_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64().filter(|number| number.is_finite()),
        Value::String(text) => {
            let compact: String = text.trim().chars().filter(|ch| *ch != ',').collect();
            compact.parse::<f64>().ok().filter(|number| number.is_finite())
        }
        _ => None,
    }
}

/// One calendar month after the RFC 3339 time `start` (the end of a billing
/// cycle that began then), Unix milliseconds; the day is clamped to the
/// target month's length.
fn one_month_after(start: &str) -> Option<i64> {
    let start_ms = parse_reset_time_ms(start)?;
    let bytes = start.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = start.get(0..4)?.parse().ok()?;
    let month: i64 = start.get(5..7)?.parse().ok()?;
    let day: i64 = start.get(8..10)?.parse().ok()?;
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let next_day = day.min(days_in_month(next_year, next_month));
    let date_shift_days =
        days_from_civil(next_year, next_month, next_day) - days_from_civil(year, month, day);
    Some(start_ms + date_shift_days * DAY_SECONDS * 1_000)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        _ => 28,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`, <https://howardhinnant.github.io/date_algorithms.html>).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_month_after_clamps_the_day_and_crosses_the_year() {
        let at = |raw: &str| parse_reset_time_ms(raw).expect("a time");
        assert_eq!(
            one_month_after("2026-10-01T00:00:00Z"),
            Some(at("2026-11-01T00:00:00Z"))
        );
        assert_eq!(
            one_month_after("2026-12-15T08:00:00Z"),
            Some(at("2027-01-15T08:00:00Z"))
        );
        assert_eq!(
            one_month_after("2026-01-31T00:00:00Z"),
            Some(at("2026-02-28T00:00:00Z"))
        );
        assert_eq!(
            one_month_after("2028-01-31T00:00:00Z"),
            Some(at("2028-02-29T00:00:00Z"))
        );
        assert_eq!(one_month_after("not a time"), None);
    }

    #[test]
    fn window_lengths_name_their_kind() {
        assert_eq!(kind_for_seconds(18_000), WindowKind::Rolling5h);
        assert_eq!(kind_for_seconds(604_800), WindowKind::Weekly);
        assert_eq!(kind_for_seconds(86_400), WindowKind::Daily);
        assert_eq!(kind_for_seconds(7_200), WindowKind::Other);
        assert_eq!(
            window_seconds_from_text(Some("5-hour session")),
            Some(18_000)
        );
        assert_eq!(
            window_seconds_from_text(Some("Weekly limit")),
            Some(604_800)
        );
        assert_eq!(window_seconds_from_text(Some("Opus")), None);
    }

    #[test]
    fn grok_maps_the_window_length_to_its_kind() {
        let body = json!({"windowSizeSeconds": 7200, "remainingQueries": 15, "totalQueries": 20});
        let (variant, windows) = read_page(
            BrowserService::Grok,
            PageReading::Json {
                body: &body,
                now_ms: 0,
            },
        )
        .expect("reads");
        assert_eq!(variant, "grok_json_v1");
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window_kind, WindowKind::Other);
        assert_eq!(windows[0].window_seconds, Some(7_200));
        assert_eq!(windows[0].used, Some(5.0));
        let daily = json!({"windowSizeSeconds": 86400, "remainingQueries": 0, "totalQueries": 20});
        let (_, windows) = read_page(
            BrowserService::Grok,
            PageReading::Json {
                body: &daily,
                now_ms: 0,
            },
        )
        .expect("reads");
        assert_eq!(windows[0].window_kind, WindowKind::Daily);
        assert_eq!(windows[0].status, WindowStatus::Limited);
        // No remaining count: no reading, not a guess.
        let partial = json!({"windowSizeSeconds": 7200, "totalQueries": 20});
        let drift = read_page(
            BrowserService::Grok,
            PageReading::Json {
                body: &partial,
                now_ms: 0,
            },
        )
        .expect_err("drift");
        assert_eq!(drift.error.error_class(), "missing_field");
        assert_eq!(drift.error.variant(), "grok_json_v1");
    }
}

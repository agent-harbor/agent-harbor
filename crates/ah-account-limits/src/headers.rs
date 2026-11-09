// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limit headers of provider responses (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 1: passive recording in the proxy"; milestone AL2).
//!
//! [`parse_limit_headers`] is the one header table of the workspace. The
//! proxy runs it on every response it relays and records the windows it
//! returns ([`HeaderWindow::into_observation`]), and
//! `ah_credentials::classify_upstream_fault` derives its exhausted windows
//! from the same output (the windows whose status is `limited`), so the
//! recorder and the fault classifier cannot drift apart.
//!
//! The header families:
//!
//! * **Anthropic unified (subscription)**,
//!   `anthropic-ratelimit-unified-<w>-{utilization,reset,status,surpassed-threshold}`
//!   for `<w>` in `5h`, `7d`, `7d_oi` and `overage` (the four families Claude
//!   Code 2.1.300 reads). `-utilization` is a fraction from 0 to 1 (above 1
//!   while a limit is exceeded), so `used_percent = utilization * 100`; a
//!   value outside `[0, 1.5]` is refused rather than guessed at, and the
//!   whole window is dropped unless its `-status` is `rejected` (then only the
//!   share is dropped). `-reset` is Unix seconds. `-status` is `allowed`,
//!   `allowed_warning` or `rejected`; other values are ignored. An unknown
//!   `<w>` (Claude Code also receives `slow-budget`, `grace-5h`, …) becomes an
//!   `other` window scoped by its label, whose status only an explicit
//!   `-status` sets: the meaning of its utilization is not known. The aggregate
//!   `anthropic-ratelimit-unified-{status,reset,representative-claim}` names a
//!   window by its claim and is used only for a window that has no headers of
//!   its own.
//! * **Anthropic API key**,
//!   `anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-{limit,remaining,reset}`
//!   (reset in RFC 3339), `per_minute` scoped by the counter
//!   (<https://docs.anthropic.com/en/api/rate-limits#response-headers>).
//! * **Codex (ChatGPT backend)**,
//!   `x-<limit_id>-{primary,secondary}-{used-percent,window-minutes,reset-at}`
//!   with the older `-reset-after-seconds` accepted, and
//!   `x-codex-credits-{has-credits,unlimited,balance}`. The rules follow
//!   `parse_rate_limit_for_limit` and `parse_all_rate_limits` in
//!   `third-party/codex/codex-rs/codex-api/src/rate_limits.rs`.
//! * **OpenAI-compatible APIs**, `x-ratelimit-{limit,remaining,reset}-{requests,tokens}`,
//!   whose reset is a Go-style duration (`6m0s`), so `reset_basis = relative`
//!   (<https://platform.openai.com/docs/guides/rate-limits#rate-limits-in-headers>).
//!
//! Only the header names above are read, and only numbers, statuses and the
//! Codex limit name are kept, so nothing parsed here can carry an
//! authorization header, a cookie or a body.

use std::collections::BTreeMap;
use std::time::Duration;

use ah_breakage_report::{ChangedField, ErrorClass, Expected, FieldPath, Observed};

use crate::model::{
    FIVE_HOURS_SECONDS, LimitProvider, LimitSource, ObservationId, ResetBasis, SEVEN_DAYS_SECONDS,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};

/// The largest Anthropic unified `-utilization` accepted (150 %). A limit can
/// be exceeded, so values above 1 occur; anything beyond this is taken as a
/// change of scale and refused.
pub const UNIFIED_UTILIZATION_MAX: f64 = 1.5;

/// The used share at which a window without a provider status reads as
/// `warning` (spec § `account_limit_windows`, `status`).
pub const WARNING_USED_PERCENT: f64 = 80.0;

/// The used share at which a window without a provider status reads as
/// `limited`.
pub const LIMITED_USED_PERCENT: f64 = 100.0;

/// Codex's window length of a five-hour window, in minutes.
const CODEX_FIVE_HOUR_MINUTES: i64 = 300;
/// Codex's window length of a weekly window, in minutes.
const CODEX_WEEKLY_MINUTES: i64 = 10_080;

const UNIFIED_PREFIX: &str = "anthropic-ratelimit-unified-";

/// A header family: which provider convention a window was read from. Its
/// spelling is the window's `source_detail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HeaderFamily {
    /// `anthropic-ratelimit-unified-*` (Claude subscriptions).
    AnthropicUnified,
    /// `anthropic-ratelimit-{requests,tokens,…}-*` (Anthropic API keys).
    AnthropicApi,
    /// `x-<limit_id>-{primary,secondary}-*` (Codex on a ChatGPT plan).
    Codex,
    /// `x-codex-credits-*`.
    CodexCredits,
    /// `x-ratelimit-*` (OpenAI and OpenAI-compatible APIs).
    OpenAiRateLimit,
}

impl HeaderFamily {
    /// Every family, in parse order.
    pub const ALL: &'static [HeaderFamily] = &[
        HeaderFamily::AnthropicUnified,
        HeaderFamily::AnthropicApi,
        HeaderFamily::Codex,
        HeaderFamily::CodexCredits,
        HeaderFamily::OpenAiRateLimit,
    ];

    /// The `proxy_header` surface the family is registered as in the breakage
    /// registry (milestone AL22): one per family the parser reads, the Codex
    /// credits headers with the Codex limits. `x-ratelimit-*` is registered
    /// as OpenAI's, the convention's origin.
    pub fn surface(self) -> &'static str {
        match self {
            HeaderFamily::AnthropicUnified => "anthropic.ratelimit_unified_headers",
            HeaderFamily::AnthropicApi => "anthropic_api.ratelimit_headers",
            HeaderFamily::Codex | HeaderFamily::CodexCredits => "openai_chatgpt.codex_headers",
            HeaderFamily::OpenAiRateLimit => "openai_api.ratelimit_headers",
        }
    }

    /// The stored `source_detail` spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            HeaderFamily::AnthropicUnified => "anthropic-ratelimit-unified",
            HeaderFamily::AnthropicApi => "anthropic-ratelimit",
            HeaderFamily::Codex => "x-codex",
            HeaderFamily::CodexCredits => "x-codex-credits",
            HeaderFamily::OpenAiRateLimit => "x-ratelimit",
        }
    }

    /// The families a response of `provider` is read for. A family only
    /// another provider sends is ignored, so that, say, a gateway's
    /// `x-ratelimit-*` headers on an Anthropic response are not recorded as
    /// the subscription's windows. [`LimitProvider::Unknown`] reads every
    /// family (the fault classifier, which serves every provider, uses it).
    pub fn for_provider(provider: LimitProvider) -> &'static [HeaderFamily] {
        use HeaderFamily as F;
        match provider {
            LimitProvider::Anthropic | LimitProvider::AnthropicApi => {
                &[F::AnthropicUnified, F::AnthropicApi]
            }
            LimitProvider::OpenAiChatgpt | LimitProvider::OpenAiApi => {
                &[F::Codex, F::CodexCredits, F::OpenAiRateLimit]
            }
            // The Kimi Code membership's gateway is Anthropic-compatible
            // (milestone AL32), so an `anthropic-ratelimit-*` family is the
            // shape to expect; gateways of this kind also emit the OpenAI
            // convention. Which it sends — if any — is unconfirmed, and
            // whichever it is, it is read.
            LimitProvider::KimiCode => &[F::AnthropicUnified, F::AnthropicApi, F::OpenAiRateLimit],
            LimitProvider::Unknown => F::ALL,
            LimitProvider::GoogleCodeAssist
            | LimitProvider::GoogleApi
            | LimitProvider::GithubCopilot
            | LimitProvider::Cursor
            | LimitProvider::Xai
            | LimitProvider::OpenRouter
            | LimitProvider::DeepSeek
            | LimitProvider::Moonshot
            | LimitProvider::Zai
            | LimitProvider::Minimax
            | LimitProvider::Qwen => &[F::OpenAiRateLimit],
        }
    }
}

/// One window read from response headers: everything an observation holds
/// except who and when (see [`HeaderWindow::into_observation`]).
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderWindow {
    /// The family it was read from.
    pub family: HeaderFamily,
    /// The provider's own name of the window in its headers: `5h`, `7d_oi`,
    /// `primary`, `codex_other:secondary`, `requests`, `credits`, … The fault
    /// classifier reports it as the limit window's label.
    pub header_window: String,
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
    /// The limit in `unit`. For a `credits` window, the remaining balance.
    pub limit_value: Option<f64>,
    /// `requests`, `tokens` or `credits`.
    pub unit: Option<String>,
    /// The window's state.
    pub status: WindowStatus,
    /// Absolute reset time, Unix milliseconds.
    pub reset_at_ms: Option<i64>,
    /// Whether `reset_at_ms` was given absolutely or converted from a
    /// relative "resets in" value with the observing clock.
    pub reset_basis: ResetBasis,
    /// The window length in seconds, when the headers state it (Codex) or
    /// the family fixes it (the Anthropic unified `5h` and `7d` windows).
    pub window_seconds: Option<i64>,
}

/// Who an observation is about: the account the proxy injected for the
/// response, and its limit provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedAccount {
    /// `<agent>:<name>` ([`crate::account_id`]).
    pub account_id: String,
    /// The agent's canonical spelling (`AgentSoftware::cli_arg`).
    pub agent: String,
    /// Who enforces the account's limits.
    pub limit_provider: LimitProvider,
}

impl HeaderWindow {
    /// The observation of this window for `account`, made by `device_id` at
    /// `observed_at_ms` (the observing device's clock; the proxy runs on the
    /// device that owns the database, so no skew correction applies). Its
    /// source is `proxy_header` and its `source_detail` the header family.
    pub fn into_observation(
        self,
        account: &ObservedAccount,
        device_id: &str,
        observed_at_ms: i64,
    ) -> WindowObservation {
        let source_detail = self.family.as_str();
        self.into_observation_tagged(account, device_id, observed_at_ms, source_detail)
    }

    /// [`Self::into_observation`] with a `source_detail` of the caller's
    /// choosing, for a collector that reads response headers on a path of its
    /// own and must stay countable apart from the proxy's passive reading
    /// (the setup-token probe, [`crate::SETUP_TOKEN_PROBE_SOURCE_DETAIL`]).
    /// The source stays `proxy_header`: the windows are still header
    /// readings, and every reader that ranks or labels by source treats them
    /// as such.
    pub fn into_observation_tagged(
        self,
        account: &ObservedAccount,
        device_id: &str,
        observed_at_ms: i64,
        source_detail: &str,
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
                source: LimitSource::ProxyHeader,
                source_detail: Some(source_detail.to_string()),
                device_id: device_id.to_string(),
                observation_id: ObservationId::generate(observed_at_ms),
            },
            observed_at_raw_ms: observed_at_ms,
            reset_basis: self.reset_basis,
        }
    }
}

/// Response headers by lowercase name, with trimmed, non-empty values.
struct Headers {
    by_name: BTreeMap<String, String>,
}

impl Headers {
    fn new<I, N, V>(headers: I) -> Self
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let by_name = headers
            .into_iter()
            .filter_map(|(name, value)| {
                let value = value.as_ref().trim();
                (!value.is_empty()).then(|| (name.as_ref().to_ascii_lowercase(), value.to_string()))
            })
            .collect();
        Self { by_name }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.by_name.get(name).map(String::as_str)
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.get(name)?.parse::<f64>().ok().filter(|value| value.is_finite())
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        self.by_name.keys().map(String::as_str)
    }
}

/// Parse the limit headers of one response of `provider`, observed at
/// `now_ms` (the clock relative resets are anchored to). The windows are
/// returned in a deterministic order: by family, then by window.
///
/// `headers` is any sequence of `(name, value)` pairs; names are compared
/// case-insensitively. Headers of other families, and of families
/// `provider` does not send ([`HeaderFamily::for_provider`]), are ignored.
pub fn parse_limit_headers<I, N, V>(
    provider: LimitProvider,
    headers: I,
    now_ms: i64,
) -> Vec<HeaderWindow>
where
    I: IntoIterator<Item = (N, V)>,
    N: AsRef<str>,
    V: AsRef<str>,
{
    read_limit_headers(provider, headers, now_ms).windows
}

/// What one response's limit headers said: the windows
/// ([`parse_limit_headers`]) and the values the table read and rejected
/// ([`HeaderDrift`], milestone AL22).
#[derive(Debug, Clone, PartialEq)]
pub struct HeaderReading {
    /// The windows, as [`parse_limit_headers`] returns them.
    pub windows: Vec<HeaderWindow>,
    /// The rejected values, in table order: one per header name.
    pub drifts: Vec<HeaderDrift>,
}

/// [`parse_limit_headers`], with the values the table read and rejected.
pub fn read_limit_headers<I, N, V>(
    provider: LimitProvider,
    headers: I,
    now_ms: i64,
) -> HeaderReading
where
    I: IntoIterator<Item = (N, V)>,
    N: AsRef<str>,
    V: AsRef<str>,
{
    let headers = Headers::new(headers);
    let mut windows = Vec::new();
    let mut drifts = Vec::new();
    for family in HeaderFamily::for_provider(provider) {
        match family {
            HeaderFamily::AnthropicUnified => {
                anthropic_unified(&headers, &mut windows, &mut drifts)
            }
            HeaderFamily::AnthropicApi => anthropic_api(&headers, &mut windows, &mut drifts),
            HeaderFamily::Codex => codex(&headers, now_ms, &mut windows, &mut drifts),
            HeaderFamily::CodexCredits => codex_credits(&headers, &mut windows),
            HeaderFamily::OpenAiRateLimit => {
                let mut rejected = Vec::new();
                openai_rate_limit(&headers, now_ms, &mut windows, &mut rejected);
                // `x-ratelimit-*` is registered as OpenAI's surface; another
                // provider's gateway that sends it is not that surface.
                if matches!(
                    provider,
                    LimitProvider::OpenAiApi | LimitProvider::OpenAiChatgpt
                ) {
                    drifts.extend(rejected);
                }
            }
        }
    }
    HeaderReading { windows, drifts }
}

/// A value the header table reads and rejects (spec § Breakage telemetry,
/// `proxy_header`; milestone AL22): a unified `-utilization` outside
/// `[0, 1.5]` or not a number, a reset that the family's format does not
/// read. Only header names of the parser's own table are named
/// ([`HeaderDrift::header`] is `&'static str`): a label the table does not
/// know (`slow-budget`, `grace-5h`) and a `-status` value it ignores yield
/// none, since they are not breakage. Never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderDrift {
    /// The family the header belongs to.
    pub family: HeaderFamily,
    /// The header's name, lower-cased, from the table.
    pub header: &'static str,
    /// `value_out_of_range` or `type_mismatch`.
    pub error_class: ErrorClass,
    /// What the table reads there.
    pub expected: Expected,
    /// What it found (`out_of_range`, `unparseable`).
    pub observed: Observed,
}

impl HeaderDrift {
    fn out_of_range(family: HeaderFamily, header: &'static str) -> Self {
        HeaderDrift {
            family,
            header,
            error_class: ErrorClass::ValueOutOfRange,
            expected: Expected::Number,
            observed: Observed::OutOfRange,
        }
    }

    fn unparseable(family: HeaderFamily, header: &'static str, expected: Expected) -> Self {
        HeaderDrift {
            family,
            header,
            error_class: ErrorClass::TypeMismatch,
            expected,
            observed: Observed::Unparseable,
        }
    }

    /// The occurrence as a breakage report names it: the family's
    /// `proxy_header` surface, no variant (the header parser has none), and
    /// the header name as the one path.
    pub fn breakage(&self) -> crate::breakage::Breakage {
        crate::breakage::Breakage::Drift {
            surface: self.family.surface(),
            detail: crate::breakage::DriftDetail {
                error_class: self.error_class,
                variant: crate::variants::UNKNOWN_VARIANT,
                changed_fields: vec![
                    ChangedField::expected(FieldPath::root().push_key(self.header), self.expected)
                        .observed(self.observed),
                ],
            },
        }
    }
}

/// The unified windows the table knows (Claude Code's four), with their
/// header names as static strings, so a rejected value can be named.
const UNIFIED_KNOWN_HEADERS: &[(&str, &str, &str)] = &[
    (
        "5h",
        "anthropic-ratelimit-unified-5h-utilization",
        "anthropic-ratelimit-unified-5h-reset",
    ),
    (
        "7d",
        "anthropic-ratelimit-unified-7d-utilization",
        "anthropic-ratelimit-unified-7d-reset",
    ),
    (
        "7d_oi",
        "anthropic-ratelimit-unified-7d_oi-utilization",
        "anthropic-ratelimit-unified-7d_oi-reset",
    ),
    (
        "overage",
        "anthropic-ratelimit-unified-overage-utilization",
        "anthropic-ratelimit-unified-overage-reset",
    ),
];

/// The unified aggregate's reset.
const UNIFIED_AGGREGATE_RESET: &str = "anthropic-ratelimit-unified-reset";

/// The Anthropic API key counters and their reset headers.
const ANTHROPIC_API_COUNTERS: &[(&str, &str)] = &[
    ("input-tokens", "anthropic-ratelimit-input-tokens-reset"),
    ("output-tokens", "anthropic-ratelimit-output-tokens-reset"),
    ("requests", "anthropic-ratelimit-requests-reset"),
    ("tokens", "anthropic-ratelimit-tokens-reset"),
];

/// The OpenAI-compatible counters and their reset headers.
const OPENAI_COUNTERS: &[(&str, &str)] = &[
    ("requests", "x-ratelimit-reset-requests"),
    ("tokens", "x-ratelimit-reset-tokens"),
];

/// The reset headers of the default Codex limit's two slots.
const CODEX_DEFAULT_RESETS: &[(&str, &str)] = &[
    ("primary", "x-codex-primary-reset-at"),
    ("secondary", "x-codex-secondary-reset-at"),
];

/// A window's status from its used share alone, when the provider states
/// none: `limited` at 100 %, `warning` at 80 %, `ok` below, `unknown` with
/// no share.
pub fn status_from_used_percent(used_percent: Option<f64>) -> WindowStatus {
    match used_percent {
        Some(used) if used >= LIMITED_USED_PERCENT => WindowStatus::Limited,
        Some(used) if used >= WARNING_USED_PERCENT => WindowStatus::Warning,
        Some(_) => WindowStatus::Ok,
        None => WindowStatus::Unknown,
    }
}

/// The kind, scope, label and length of an Anthropic unified window label.
/// The labels are those Claude Code reads (`RS()` in its 2.1.300 bundle):
/// `[five_hour,5h]`, `[seven_day,7d]`, `[seven_day_overage_included,7d_oi]`
/// and `[overage,overage]`.
fn unified_window(label: &str) -> (WindowKind, String, Option<&'static str>, Option<i64>) {
    match label {
        "5h" => (
            WindowKind::Rolling5h,
            String::new(),
            Some("five_hour"),
            Some(FIVE_HOURS_SECONDS),
        ),
        "7d" => (
            WindowKind::Weekly,
            String::new(),
            Some("seven_day"),
            Some(SEVEN_DAYS_SECONDS),
        ),
        "7d_oi" => (
            WindowKind::Weekly,
            "overage_included".to_string(),
            Some("seven_day_overage_included"),
            Some(SEVEN_DAYS_SECONDS),
        ),
        "overage" => (WindowKind::Overage, String::new(), Some("overage"), None),
        other => (WindowKind::Other, other.to_string(), None, None),
    }
}

/// The unified header label of an aggregate `representative-claim`.
fn unified_label_of_claim(claim: Option<&str>) -> String {
    match claim {
        Some("five_hour") => "5h".to_string(),
        Some("seven_day") => "7d".to_string(),
        Some("seven_day_overage_included") => "7d_oi".to_string(),
        Some("overage") => "overage".to_string(),
        Some(other) => other.to_string(),
        None => "unified".to_string(),
    }
}

/// The unified `-status` values this table knows (`allowed`,
/// `allowed_warning` and `rejected`), lower-cased. Anything else is not a
/// limit status: Claude Code 2.1.300 also receives
/// `anthropic-ratelimit-unified-slow-status` (`active`, `not_needed`,
/// `budget_exhausted`, …), whose label `slow` is no limit window.
fn known_unified_status(status: Option<&str>) -> Option<String> {
    status
        .map(str::to_ascii_lowercase)
        .filter(|status| matches!(status.as_str(), "allowed" | "allowed_warning" | "rejected"))
}

/// A unified window's status: the provider's `-status` when it gives a known
/// one (an `allowed` window past its warning threshold, or at 80 %, reads as
/// `warning`), else the used share.
///
/// The used share decides only for the four windows Claude Code reads
/// (`known_window`). What another label's utilization means is not known:
/// Claude Code 2.1.300 also receives `-slow-budget-utilization` (its
/// lower-priority allowance, clamped to 1) and `-grace-5h-utilization`, and a
/// full one of those refuses no request. Reading `limited` into it would make
/// the fault classifier wait for its reset, so such a window is `unknown`
/// unless the provider states its status.
fn unified_status(
    status: Option<&str>,
    used_percent: Option<f64>,
    surpassed: bool,
    known_window: bool,
) -> WindowStatus {
    match status {
        Some("rejected") => WindowStatus::Limited,
        Some("allowed_warning") => WindowStatus::Warning,
        Some(_) => {
            if surpassed || used_percent.is_some_and(|used| used >= WARNING_USED_PERCENT) {
                WindowStatus::Warning
            } else {
                WindowStatus::Ok
            }
        }
        None if !known_window => WindowStatus::Unknown,
        None if surpassed && status_from_used_percent(used_percent) != WindowStatus::Limited => {
            WindowStatus::Warning
        }
        None => status_from_used_percent(used_percent),
    }
}

fn anthropic_unified(
    headers: &Headers,
    windows: &mut Vec<HeaderWindow>,
    drifts: &mut Vec<HeaderDrift>,
) {
    const FAMILY: HeaderFamily = HeaderFamily::AnthropicUnified;
    const SUFFIXES: [&str; 4] = ["-utilization", "-reset", "-status", "-surpassed-threshold"];
    let mut labels: Vec<String> = headers
        .names()
        .filter_map(|name| {
            let rest = name.strip_prefix(UNIFIED_PREFIX)?;
            SUFFIXES.iter().find_map(|suffix| rest.strip_suffix(suffix)).map(str::to_string)
        })
        .filter(|label| !label.is_empty())
        .collect();
    labels.sort_unstable();
    labels.dedup();

    let mut seen = Vec::new();
    for label in labels {
        let header = |suffix: &str| format!("{UNIFIED_PREFIX}{label}{suffix}");
        // `seen` holds every label that had headers, including a refused one:
        // the aggregate must not stand in for a window whose own headers were
        // refused.
        seen.push(label.clone());
        // The static names of a window the table knows, for a rejected value
        // (an unknown label is not breakage: its meaning is not known).
        let known = UNIFIED_KNOWN_HEADERS.iter().find(|(known, ..)| *known == label);
        let status = known_unified_status(headers.get(&header("-status")));
        let rejected = status.as_deref() == Some("rejected");
        let reset_text = headers.get(&header("-reset"));
        let reset_at_ms = reset_text.and_then(parse_reset_time_ms);
        if let (Some(_), None, Some((_, _, reset_header))) = (reset_text, reset_at_ms, known) {
            drifts.push(HeaderDrift::unparseable(
                FAMILY,
                reset_header,
                Expected::Number,
            ));
        }
        let utilization = match headers.get(&header("-utilization")) {
            None => None,
            Some(text) => match (text.parse::<f64>(), known) {
                (Ok(value), _)
                    if value.is_finite() && (0.0..=UNIFIED_UTILIZATION_MAX).contains(&value) =>
                {
                    Some(value)
                }
                // A rejected value of a window the table knows is breakage
                // (milestone AL22); it is refused all the same, as below.
                (parsed, Some((_, utilization_header, _))) => {
                    drifts.push(match parsed {
                        Ok(value) if !value.is_nan() => {
                            HeaderDrift::out_of_range(FAMILY, utilization_header)
                        }
                        _ => HeaderDrift::unparseable(FAMILY, utilization_header, Expected::Number),
                    });
                    if rejected {
                        None
                    } else {
                        continue;
                    }
                }
                // Out of range or not a number: the scale is not the one this
                // parser knows, so the value is refused rather than guessed
                // at, and the window with it. Except when the provider says
                // outright that the window refuses requests: an explicit
                // `rejected` does not depend on the utilization's scale, and
                // the fault classifier must not lose it.
                _ if rejected => None,
                _ => continue,
            },
        };
        let used_percent = utilization.map(|fraction| fraction * 100.0);
        let surpassed = headers.get(&header("-surpassed-threshold")).is_some();
        if used_percent.is_none() && reset_at_ms.is_none() && status.is_none() {
            continue;
        }
        let (window_kind, scope, name, window_seconds) = unified_window(&label);
        let known_window = name.is_some();
        windows.push(HeaderWindow {
            family: HeaderFamily::AnthropicUnified,
            header_window: label,
            window_kind,
            scope,
            label: name.map(str::to_string),
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status: unified_status(status.as_deref(), used_percent, surpassed, known_window),
            reset_at_ms,
            reset_basis: ResetBasis::Absolute,
            window_seconds,
        });
    }

    // The aggregate status names one window by its claim; it stands in for
    // that window only when the window has no headers of its own.
    let aggregate_status = known_unified_status(headers.get("anthropic-ratelimit-unified-status"));
    let aggregate_reset_text = headers.get(UNIFIED_AGGREGATE_RESET);
    let aggregate_reset = aggregate_reset_text.and_then(parse_reset_time_ms);
    if aggregate_reset_text.is_some() && aggregate_reset.is_none() {
        drifts.push(HeaderDrift::unparseable(
            FAMILY,
            UNIFIED_AGGREGATE_RESET,
            Expected::Number,
        ));
    }
    if aggregate_status.is_none() && aggregate_reset.is_none() {
        return;
    }
    let label =
        unified_label_of_claim(headers.get("anthropic-ratelimit-unified-representative-claim"));
    if seen.contains(&label) {
        return;
    }
    let (window_kind, scope, name, window_seconds) = unified_window(&label);
    windows.push(HeaderWindow {
        family: HeaderFamily::AnthropicUnified,
        header_window: label,
        window_kind,
        scope,
        label: name.map(str::to_string),
        used_percent: None,
        used: None,
        limit_value: None,
        unit: None,
        // The aggregate status is the provider's statement about the claimed
        // window, so it decides even for a label this table does not know.
        status: unified_status(aggregate_status.as_deref(), None, false, true),
        reset_at_ms: aggregate_reset,
        reset_basis: ResetBasis::Absolute,
        window_seconds,
    });
}

/// A request or token counter: `limit`, `remaining` and a reset.
struct Counter {
    limit: Option<f64>,
    remaining: Option<f64>,
    reset_at_ms: Option<i64>,
}

impl Counter {
    fn into_window(
        self,
        family: HeaderFamily,
        name: &str,
        reset_basis: ResetBasis,
    ) -> Option<HeaderWindow> {
        if self.limit.is_none() && self.remaining.is_none() && self.reset_at_ms.is_none() {
            return None;
        }
        let used = match (self.limit, self.remaining) {
            (Some(limit), Some(remaining)) => Some((limit - remaining).max(0.0)),
            _ => None,
        };
        let used_percent = match (used, self.limit) {
            (Some(used), Some(limit)) if limit > 0.0 => Some(used / limit * 100.0),
            _ => None,
        };
        // An exhausted counter is limited whatever its limit says; without a
        // remaining count the share decides.
        let status = match self.remaining {
            Some(remaining) if remaining <= 0.0 => WindowStatus::Limited,
            Some(_) if used_percent.is_none() => WindowStatus::Ok,
            _ => status_from_used_percent(used_percent),
        };
        let unit = if name == "requests" {
            "requests"
        } else {
            "tokens"
        };
        Some(HeaderWindow {
            family,
            header_window: name.to_string(),
            window_kind: WindowKind::PerMinute,
            scope: name.to_string(),
            label: None,
            used_percent,
            used,
            limit_value: self.limit,
            unit: Some(unit.to_string()),
            status,
            reset_at_ms: self.reset_at_ms,
            reset_basis,
            window_seconds: None,
        })
    }
}

fn anthropic_api(
    headers: &Headers,
    windows: &mut Vec<HeaderWindow>,
    drifts: &mut Vec<HeaderDrift>,
) {
    for (counter, reset_header) in ANTHROPIC_API_COUNTERS {
        let header = |part: &str| format!("anthropic-ratelimit-{counter}-{part}");
        let reset_text = headers.get(reset_header);
        let reset_at_ms = reset_text.and_then(parse_reset_time_ms);
        if reset_text.is_some() && reset_at_ms.is_none() {
            drifts.push(HeaderDrift::unparseable(
                HeaderFamily::AnthropicApi,
                reset_header,
                Expected::String,
            ));
        }
        let parsed = Counter {
            limit: headers.number(&header("limit")),
            remaining: headers.number(&header("remaining")),
            reset_at_ms,
        };
        windows.extend(parsed.into_window(
            HeaderFamily::AnthropicApi,
            counter,
            ResetBasis::Absolute,
        ));
    }
}

fn openai_rate_limit(
    headers: &Headers,
    now_ms: i64,
    windows: &mut Vec<HeaderWindow>,
    drifts: &mut Vec<HeaderDrift>,
) {
    for (counter, reset_header) in OPENAI_COUNTERS {
        let header = |part: &str| format!("x-ratelimit-{part}-{counter}");
        let reset_text = headers.get(reset_header);
        let reset_after = reset_text.and_then(parse_go_duration);
        if reset_text.is_some() && reset_after.is_none() {
            drifts.push(HeaderDrift::unparseable(
                HeaderFamily::OpenAiRateLimit,
                reset_header,
                Expected::String,
            ));
        }
        let parsed = Counter {
            limit: headers.number(&header("limit")),
            remaining: headers.number(&header("remaining")),
            reset_at_ms: reset_after.map(|wait| now_ms.saturating_add(duration_ms(wait))),
        };
        windows.extend(parsed.into_window(
            HeaderFamily::OpenAiRateLimit,
            counter,
            ResetBasis::Relative,
        ));
    }
}

/// The Codex limit ids the headers carry, normalized as Codex does
/// (lower case, `_` for `-`): `codex` and any `x-<limit_id>-primary-*` or
/// `-secondary-*` family.
fn codex_limit_ids(headers: &Headers) -> Vec<String> {
    let mut ids: Vec<String> = headers
        .names()
        .filter_map(|name| {
            let rest = name.strip_prefix("x-")?;
            ["-primary-used-percent", "-secondary-used-percent"]
                .iter()
                .find_map(|suffix| rest.strip_suffix(suffix))
        })
        .filter(|id| !id.is_empty())
        .map(|id| id.replace('-', "_"))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn codex(
    headers: &Headers,
    now_ms: i64,
    windows: &mut Vec<HeaderWindow>,
    drifts: &mut Vec<HeaderDrift>,
) {
    for id in codex_limit_ids(headers) {
        let prefix = format!("x-{}", id.replace('_', "-"));
        let default_family = id == CODEX_DEFAULT_LIMIT_ID;
        let limit_name = headers.get(&format!("{prefix}-limit-name")).map(str::to_string);
        for slot in ["primary", "secondary"] {
            let header = |part: &str| format!("{prefix}-{slot}-{part}");
            // Codex reads a window only when it has a used share
            // (`parse_rate_limit_window`).
            let Some(used_percent) = headers.number(&header("used-percent")) else {
                continue;
            };
            if used_percent < 0.0 {
                continue;
            }
            let window_minutes = headers
                .get(&header("window-minutes"))
                .and_then(|text| text.parse::<i64>().ok())
                .filter(|minutes| *minutes > 0);
            let reset_text = headers.get(&header("reset-at"));
            let reset_at = reset_text.and_then(parse_reset_time_ms);
            // Only the default limit's header names are the table's own; another
            // limit id is named by the provider.
            if default_family && reset_text.is_some() && reset_at.is_none() {
                if let Some((_, reset_header)) =
                    CODEX_DEFAULT_RESETS.iter().find(|(known, _)| *known == slot)
                {
                    drifts.push(HeaderDrift::unparseable(
                        HeaderFamily::Codex,
                        reset_header,
                        Expected::Number,
                    ));
                }
            }
            let (reset_at_ms, reset_basis) = match reset_at {
                Some(at) => (Some(at), ResetBasis::Absolute),
                None => match headers
                    .number(&header("reset-after-seconds"))
                    .filter(|seconds| *seconds >= 0.0)
                {
                    Some(seconds) => (
                        Some(now_ms.saturating_add((seconds * 1000.0) as i64)),
                        ResetBasis::Relative,
                    ),
                    None => (None, ResetBasis::Absolute),
                },
            };
            // Codex's own rule: a 0 % window with no length and no reset
            // carries no data.
            if used_percent == 0.0 && window_minutes.is_none() && reset_at_ms.is_none() {
                continue;
            }
            let (window_kind, scope) =
                codex_window_kind_and_scope(&id, slot, window_minutes.map(|minutes| minutes * 60));
            let header_window = if default_family {
                slot.to_string()
            } else {
                format!("{id}:{slot}")
            };
            windows.push(HeaderWindow {
                family: HeaderFamily::Codex,
                header_window,
                window_kind,
                scope,
                label: limit_name.clone().filter(|_| !default_family),
                used_percent: Some(used_percent),
                used: None,
                limit_value: None,
                unit: None,
                status: status_from_used_percent(Some(used_percent)),
                reset_at_ms,
                reset_basis,
                window_seconds: window_minutes.map(|minutes| minutes * 60),
            });
        }
    }
}

/// The Codex limit id of the account-wide plan windows (`x-codex-*`, and
/// the top-level `rate_limit` of `/backend-api/wham/usage`).
pub(crate) const CODEX_DEFAULT_LIMIT_ID: &str = "codex";

/// The kind and scope of a Codex window, shared by the `x-<limit_id>-*`
/// headers and the `/backend-api/wham/usage` body so that both name the same
/// window (and so merge into one row).
///
/// The kind comes from the window length in seconds: five hours is
/// `rolling_5h`, a week is `weekly`, any other length `other`. Without a
/// length the slot's conventional window is assumed (primary five hours,
/// secondary weekly), as `limit_reset` always did. A non-default limit id
/// (`id`, normalized as Codex does) scopes its windows; an `other` window also
/// carries its slot, so that a primary and a secondary window of unusual
/// lengths stay two windows.
pub(crate) fn codex_window_kind_and_scope(
    id: &str,
    slot: &str,
    window_seconds: Option<i64>,
) -> (WindowKind, String) {
    let window_kind = match window_seconds {
        Some(seconds) if seconds == CODEX_FIVE_HOUR_MINUTES * 60 => WindowKind::Rolling5h,
        Some(seconds) if seconds == CODEX_WEEKLY_MINUTES * 60 => WindowKind::Weekly,
        Some(_) => WindowKind::Other,
        None if slot == "primary" => WindowKind::Rolling5h,
        None => WindowKind::Weekly,
    };
    let scope = match (id == CODEX_DEFAULT_LIMIT_ID, window_kind) {
        (true, WindowKind::Other) => slot.to_string(),
        (true, _) => String::new(),
        (false, WindowKind::Other) => format!("{id}/{slot}"),
        (false, _) => id.to_string(),
    };
    (window_kind, scope)
}

/// The stored balance and label of a Codex credits snapshot (the
/// `x-codex-credits-*` headers, or the `credits` object of
/// `/backend-api/wham/usage`).
///
/// A balance is not a limit window: running out of credits does not by
/// itself refuse requests (the plan windows say when that happens), so the
/// window is `ok` and `limit_value` carries the remaining balance. An
/// unlimited balance is stored as no value with the label `unlimited`.
pub(crate) fn codex_credits_balance(
    has_credits: bool,
    unlimited: bool,
    balance: Option<f64>,
) -> (Option<f64>, Option<String>) {
    if unlimited {
        (None, Some("unlimited".to_string()))
    } else {
        (balance.or((!has_credits).then_some(0.0)), None)
    }
}

/// `true`/`1` or `false`/`0`, as Codex's `parse_header_bool` reads them.
fn header_bool(headers: &Headers, name: &str) -> Option<bool> {
    let raw = headers.get(name)?;
    if raw.eq_ignore_ascii_case("true") || raw == "1" {
        Some(true)
    } else if raw.eq_ignore_ascii_case("false") || raw == "0" {
        Some(false)
    } else {
        None
    }
}

fn codex_credits(headers: &Headers, windows: &mut Vec<HeaderWindow>) {
    // Codex requires both flags (`parse_credits_snapshot`).
    let (Some(has_credits), Some(unlimited)) = (
        header_bool(headers, "x-codex-credits-has-credits"),
        header_bool(headers, "x-codex-credits-unlimited"),
    ) else {
        return;
    };
    let (limit_value, label) = codex_credits_balance(
        has_credits,
        unlimited,
        headers.number("x-codex-credits-balance"),
    );
    windows.push(HeaderWindow {
        family: HeaderFamily::CodexCredits,
        header_window: "credits".to_string(),
        window_kind: WindowKind::Credits,
        scope: String::new(),
        label,
        used_percent: None,
        used: None,
        limit_value,
        unit: Some("credits".to_string()),
        status: WindowStatus::Ok,
        reset_at_ms: None,
        reset_basis: ResetBasis::Absolute,
        window_seconds: None,
    });
}

/// A reset time as Unix milliseconds: Unix seconds (integer or fractional),
/// Unix milliseconds (13 or more digits), or an RFC 3339 timestamp
/// (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>). Negative or
/// malformed values are `None`.
pub fn parse_reset_time_ms(value: &str) -> Option<i64> {
    let value = value.trim();
    if let Ok(number) = value.parse::<f64>() {
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        // Epoch seconds stay below 1e12 until the year 33658; anything larger
        // is already milliseconds.
        let ms = if number >= 1e12 {
            number
        } else {
            number * 1000.0
        };
        return (ms < i64::MAX as f64).then_some(ms as i64);
    }
    parse_rfc3339_ms(value)
}

/// Parse `YYYY-MM-DD(T|t| )HH:MM:SS[.fraction](Z|z|±HH:MM)` as Unix
/// milliseconds (RFC 3339 § 5.6). Leap seconds (`:60`) are refused.
pub fn parse_rfc3339_ms(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        if slice.is_empty() || !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut index = 19;
    let mut fraction_ms = 0i64;
    if bytes.get(index) == Some(&b'.') {
        let start = index + 1;
        let mut end = start;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start {
            return None;
        }
        // Milliseconds: the first three fractional digits, right-padded.
        let mut ms_digits = value[start..end.min(start + 3)].to_string();
        while ms_digits.len() < 3 {
            ms_digits.push('0');
        }
        fraction_ms = ms_digits.parse().ok()?;
        index = end;
    }
    let offset_seconds = match bytes.get(index)? {
        b'Z' | b'z' if index + 1 == bytes.len() => 0,
        sign @ (b'+' | b'-') if index + 6 == bytes.len() && bytes[index + 3] == b':' => {
            let hours = digits(index + 1..index + 3)?;
            let minutes = digits(index + 4..index + 6)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = hours * 3600 + minutes * 60;
            if *sign == b'+' { offset } else { -offset }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds * 1000 + fraction_ms)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

pub(crate) fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`, <https://howardhinnant.github.io/date_algorithms.html#days_from_civil>).
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// An OpenAI `x-ratelimit-reset-*` value: a Go-style duration (`1s`, `6m0s`,
/// `1h2m3.5s`, `250ms`; <https://pkg.go.dev/time#ParseDuration>).
pub fn parse_go_duration(value: &str) -> Option<Duration> {
    let mut total = 0f64;
    let mut number = String::new();
    let mut chars = value.trim().chars().peekable();
    let mut any = false;
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            continue;
        }
        let amount: f64 = number.parse().ok()?;
        number.clear();
        let unit_secs = match ch {
            'h' => 3600.0,
            'm' if chars.peek() == Some(&'s') => {
                chars.next();
                0.001
            }
            'm' => 60.0,
            's' => 1.0,
            _ => return None,
        };
        total += amount * unit_secs;
        any = true;
    }
    if !number.is_empty() {
        return None;
    }
    if !any {
        return None;
    }
    // `try_from_secs_f64`, not `from_secs_f64`: a value beyond `Duration`'s
    // range (`99999999999999999999h` from a misbehaving upstream) is refused
    // instead of panicking the proxy's response path.
    Duration::try_from_secs_f64(total).ok()
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: i64 = 1_760_000_000_000;

    fn secs_from_now(offset: i64) -> String {
        (NOW_MS / 1000 + offset).to_string()
    }

    fn parse(provider: LimitProvider, pairs: &[(&str, &str)]) -> Vec<HeaderWindow> {
        parse_limit_headers(provider, pairs.iter().copied(), NOW_MS)
    }

    fn window<'a>(windows: &'a [HeaderWindow], kind: WindowKind, scope: &str) -> &'a HeaderWindow {
        windows
            .iter()
            .find(|window| window.window_kind == kind && window.scope == scope)
            .unwrap_or_else(|| panic!("no {kind}/{scope:?} window in {windows:#?}"))
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("a value");
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn test_parse_limit_headers_anthropic_unified_windows() {
        let reset_5h = secs_from_now(3_600);
        let reset_7d = secs_from_now(3 * 86_400);
        let reset_oi = secs_from_now(4 * 86_400);
        let reset_overage = secs_from_now(20 * 86_400);
        let windows = parse(
            LimitProvider::Anthropic,
            &[
                ("Anthropic-Ratelimit-Unified-5h-Utilization", "0.72"),
                ("anthropic-ratelimit-unified-5h-reset", &reset_5h),
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-7d-utilization", "0.85"),
                ("anthropic-ratelimit-unified-7d-reset", &reset_7d),
                ("anthropic-ratelimit-unified-7d-status", "allowed_warning"),
                ("anthropic-ratelimit-unified-7d-surpassed-threshold", "0.75"),
                ("anthropic-ratelimit-unified-7d_oi-utilization", "1.02"),
                ("anthropic-ratelimit-unified-7d_oi-reset", &reset_oi),
                ("anthropic-ratelimit-unified-7d_oi-status", "rejected"),
                ("anthropic-ratelimit-unified-overage-utilization", "0.1"),
                ("anthropic-ratelimit-unified-overage-reset", &reset_overage),
                ("anthropic-ratelimit-unified-overage-status", "allowed"),
                // An authorization-shaped header is never read.
                ("authorization", "Bearer invented-not-a-token"),
            ],
        );
        assert_eq!(windows.len(), 4, "{windows:#?}");

        let five_hour = window(&windows, WindowKind::Rolling5h, "");
        assert_close(five_hour.used_percent, 72.0);
        assert_eq!(five_hour.reset_at_ms, Some((NOW_MS / 1000 + 3_600) * 1000));
        assert_eq!(five_hour.status, WindowStatus::Ok);
        assert_eq!(five_hour.window_seconds, Some(FIVE_HOURS_SECONDS));
        assert_eq!(five_hour.label.as_deref(), Some("five_hour"));
        assert_eq!(five_hour.header_window, "5h");
        assert_eq!(five_hour.family, HeaderFamily::AnthropicUnified);
        assert_eq!(five_hour.reset_basis, ResetBasis::Absolute);

        let weekly = window(&windows, WindowKind::Weekly, "");
        assert_close(weekly.used_percent, 85.0);
        assert_eq!(weekly.status, WindowStatus::Warning);
        assert_eq!(weekly.window_seconds, Some(SEVEN_DAYS_SECONDS));

        let overage_included = window(&windows, WindowKind::Weekly, "overage_included");
        assert_close(overage_included.used_percent, 102.0);
        assert_eq!(overage_included.status, WindowStatus::Limited);
        assert_eq!(
            overage_included.reset_at_ms,
            Some((NOW_MS / 1000 + 4 * 86_400) * 1000)
        );

        let overage = window(&windows, WindowKind::Overage, "");
        assert_close(overage.used_percent, 10.0);
        assert_eq!(overage.status, WindowStatus::Ok);

        // Negative control: API-key counters only give per-minute windows.
        let api_only = parse(
            LimitProvider::AnthropicApi,
            &[
                ("anthropic-ratelimit-requests-limit", "50"),
                ("anthropic-ratelimit-requests-remaining", "10"),
                ("anthropic-ratelimit-requests-reset", "2025-10-09T08:53:20Z"),
                ("anthropic-ratelimit-tokens-limit", "40000"),
                ("anthropic-ratelimit-tokens-remaining", "0"),
                (
                    "anthropic-ratelimit-tokens-reset",
                    "2025-10-09T08:53:30.250+00:00",
                ),
            ],
        );
        assert_eq!(api_only.len(), 2, "{api_only:#?}");
        assert!(api_only.iter().all(|w| w.window_kind == WindowKind::PerMinute));
        assert!(!api_only.iter().any(|w| w.window_kind == WindowKind::Rolling5h));
        let requests = window(&api_only, WindowKind::PerMinute, "requests");
        assert_eq!(requests.used, Some(40.0));
        assert_eq!(requests.limit_value, Some(50.0));
        assert_close(requests.used_percent, 80.0);
        assert_eq!(requests.status, WindowStatus::Warning);
        assert_eq!(requests.unit.as_deref(), Some("requests"));
        assert_eq!(requests.reset_at_ms, Some(1_760_000_000_000));
        let tokens = window(&api_only, WindowKind::PerMinute, "tokens");
        assert_eq!(tokens.status, WindowStatus::Limited);
        assert_eq!(tokens.reset_at_ms, Some(1_760_000_010_250));

        // Negative control: a utilization of 72 is a percentage, not the
        // documented fraction, and produces no window.
        let out_of_range = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-5h-utilization", "72"),
                ("anthropic-ratelimit-unified-5h-reset", &reset_5h),
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
            ],
        );
        assert!(out_of_range.is_empty(), "{out_of_range:#?}");
        // The boundary itself is accepted.
        let at_bound = parse(
            LimitProvider::Anthropic,
            &[("anthropic-ratelimit-unified-5h-utilization", "1.5")],
        );
        assert_close(at_bound[0].used_percent, 150.0);
        assert_eq!(at_bound[0].status, WindowStatus::Limited);
        for refused in ["-0.01", "1.5001", "NaN", "inf", "seventy"] {
            assert!(
                parse(
                    LimitProvider::Anthropic,
                    &[("anthropic-ratelimit-unified-7d-utilization", refused)]
                )
                .is_empty(),
                "{refused}"
            );
        }
    }

    #[test]
    fn unified_aggregate_stands_in_only_for_a_window_without_headers() {
        let reset = secs_from_now(600);
        let aggregate_only = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-status", "rejected"),
                ("anthropic-ratelimit-unified-reset", &reset),
                (
                    "anthropic-ratelimit-unified-representative-claim",
                    "seven_day",
                ),
            ],
        );
        assert_eq!(aggregate_only.len(), 1);
        let weekly = window(&aggregate_only, WindowKind::Weekly, "");
        assert_eq!(weekly.status, WindowStatus::Limited);
        assert_eq!(weekly.used_percent, None);

        let shadowed = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-7d-utilization", "0.2"),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
                ("anthropic-ratelimit-unified-status", "rejected"),
                ("anthropic-ratelimit-unified-reset", &reset),
                (
                    "anthropic-ratelimit-unified-representative-claim",
                    "seven_day",
                ),
            ],
        );
        assert_eq!(shadowed.len(), 1);
        assert_eq!(shadowed[0].status, WindowStatus::Ok);

        let unclaimed = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-status", "rejected"),
                ("anthropic-ratelimit-unified-reset", &reset),
            ],
        );
        let other = window(&unclaimed, WindowKind::Other, "unified");
        assert_eq!(other.header_window, "unified");
        assert_eq!(other.status, WindowStatus::Limited);
    }

    #[test]
    fn test_parse_limit_headers_codex_window_minutes_select_kind() {
        let windows = parse(
            LimitProvider::OpenAiChatgpt,
            &[
                ("x-codex-primary-used-percent", "42.5"),
                ("x-codex-primary-window-minutes", "300"),
                ("x-codex-primary-reset-at", &secs_from_now(7_200)),
                ("x-codex-secondary-used-percent", "81"),
                ("x-codex-secondary-window-minutes", "10080"),
                ("x-codex-secondary-reset-after-seconds", "86400"),
                ("x-codex-other-primary-used-percent", "100"),
                ("x-codex-other-primary-window-minutes", "60"),
                ("x-codex-other-primary-reset-at", &secs_from_now(900)),
                ("x-codex-other-secondary-used-percent", "5"),
                ("x-codex-other-secondary-window-minutes", "300"),
                ("x-codex-other-limit-name", "GPT-5 Codex Mini"),
                ("x-codex-credits-has-credits", "true"),
                ("x-codex-credits-unlimited", "false"),
                ("x-codex-credits-balance", "12.5"),
            ],
        );
        assert_eq!(windows.len(), 5, "{windows:#?}");

        let primary = window(&windows, WindowKind::Rolling5h, "");
        assert_close(primary.used_percent, 42.5);
        assert_eq!(primary.window_seconds, Some(18_000));
        assert_eq!(primary.reset_at_ms, Some((NOW_MS / 1000 + 7_200) * 1000));
        assert_eq!(primary.reset_basis, ResetBasis::Absolute);
        assert_eq!(primary.status, WindowStatus::Ok);
        assert_eq!(primary.label, None);

        let secondary = window(&windows, WindowKind::Weekly, "");
        assert_eq!(secondary.window_seconds, Some(604_800));
        assert_eq!(secondary.reset_at_ms, Some(NOW_MS + 86_400_000));
        assert_eq!(secondary.reset_basis, ResetBasis::Relative);
        assert_eq!(secondary.status, WindowStatus::Warning);

        // Another length maps to `other` with its length kept; a non-default
        // limit id becomes the scope and its limit name the label.
        let other = window(&windows, WindowKind::Other, "codex_other/primary");
        assert_eq!(other.window_seconds, Some(3_600));
        assert_eq!(other.status, WindowStatus::Limited);
        assert_eq!(other.label.as_deref(), Some("GPT-5 Codex Mini"));
        assert_eq!(other.header_window, "codex_other:primary");
        let other_5h = window(&windows, WindowKind::Rolling5h, "codex_other");
        assert_close(other_5h.used_percent, 5.0);

        let credits = window(&windows, WindowKind::Credits, "");
        assert_eq!(credits.limit_value, Some(12.5));
        assert_eq!(credits.unit.as_deref(), Some("credits"));
        assert_eq!(credits.status, WindowStatus::Ok);
        assert_eq!(credits.family, HeaderFamily::CodexCredits);

        // Without a length the slot's conventional window is assumed, and a
        // 0 % window with nothing else carries no data (Codex's rule).
        let bare = parse(
            LimitProvider::OpenAiChatgpt,
            &[
                ("x-codex-primary-used-percent", "100"),
                ("x-codex-primary-reset-after-seconds", "480"),
                ("x-codex-secondary-used-percent", "0"),
            ],
        );
        assert_eq!(bare.len(), 1, "{bare:#?}");
        assert_eq!(bare[0].window_kind, WindowKind::Rolling5h);
        assert_eq!(bare[0].window_seconds, None);
        assert_eq!(bare[0].status, WindowStatus::Limited);

        // Credits need both flags; unlimited credits carry no balance.
        assert!(
            parse(
                LimitProvider::OpenAiChatgpt,
                &[("x-codex-credits-balance", "3")]
            )
            .is_empty()
        );
        let unlimited = parse(
            LimitProvider::OpenAiChatgpt,
            &[
                ("x-codex-credits-has-credits", "1"),
                ("x-codex-credits-unlimited", "1"),
            ],
        );
        assert_eq!(unlimited[0].limit_value, None);
        assert_eq!(unlimited[0].label.as_deref(), Some("unlimited"));
    }

    #[test]
    fn openai_rate_limit_counters_are_relative_per_minute_windows() {
        let windows = parse(
            LimitProvider::OpenAiApi,
            &[
                ("x-ratelimit-limit-requests", "500"),
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-reset-requests", "6m0s"),
                ("x-ratelimit-limit-tokens", "30000"),
                ("x-ratelimit-remaining-tokens", "29000"),
                ("x-ratelimit-reset-tokens", "250ms"),
            ],
        );
        let requests = window(&windows, WindowKind::PerMinute, "requests");
        assert_eq!(requests.status, WindowStatus::Limited);
        assert_eq!(requests.reset_at_ms, Some(NOW_MS + 360_000));
        assert_eq!(requests.reset_basis, ResetBasis::Relative);
        let tokens = window(&windows, WindowKind::PerMinute, "tokens");
        assert_eq!(tokens.used, Some(1_000.0));
        assert_eq!(tokens.status, WindowStatus::Ok);
        assert_eq!(tokens.reset_at_ms, Some(NOW_MS + 250));
    }

    #[test]
    fn families_follow_the_provider() {
        let mixed: &[(&str, &str)] = &[
            ("anthropic-ratelimit-unified-5h-utilization", "0.5"),
            ("x-codex-primary-used-percent", "50"),
            ("x-ratelimit-remaining-requests", "3"),
        ];
        let kinds = |provider| {
            parse(provider, mixed)
                .into_iter()
                .map(|window| window.family)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(LimitProvider::Anthropic),
            vec![HeaderFamily::AnthropicUnified]
        );
        assert_eq!(
            kinds(LimitProvider::OpenAiChatgpt),
            vec![HeaderFamily::Codex, HeaderFamily::OpenAiRateLimit]
        );
        assert_eq!(
            kinds(LimitProvider::OpenRouter),
            vec![HeaderFamily::OpenAiRateLimit]
        );
        assert_eq!(kinds(LimitProvider::Unknown).len(), 3);
        assert!(parse(LimitProvider::Anthropic, &[]).is_empty());
    }

    #[test]
    fn into_observation_names_the_account_and_keeps_no_header_text() {
        let account = ObservedAccount {
            account_id: "claude:work-a".to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
        };
        let mut windows = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-5h-utilization", "0.25"),
                ("authorization", "Bearer invented-not-a-token"),
            ],
        );
        let observation = windows.remove(0).into_observation(&account, "device-1", NOW_MS);
        assert_eq!(observation.values.account_id, "claude:work-a");
        assert_eq!(observation.values.source, LimitSource::ProxyHeader);
        assert_eq!(
            observation.values.source_detail.as_deref(),
            Some("anthropic-ratelimit-unified")
        );
        assert_eq!(observation.values.observed_at_ms, NOW_MS);
        assert_eq!(observation.observed_at_raw_ms, NOW_MS);
        assert_eq!(observation.values.device_id, "device-1");
        let json = serde_json::to_string(&observation).expect("serialize");
        assert!(!json.contains("invented-not-a-token"), "{json}");
    }

    /// A reading made on the proxy's own path keeps its header family as
    /// `source_detail`; the same window read for a caller that names its own
    /// detail (the setup-token probe) carries that one, and nothing else of
    /// the observation differs.
    #[test]
    fn test_a_tagged_observation_differs_from_the_proxy_one_only_in_source_detail() {
        let account = ObservedAccount {
            account_id: "claude:work-a".to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
        };
        let window = || {
            parse(
                LimitProvider::Anthropic,
                &[("anthropic-ratelimit-unified-5h-utilization", "0.25")],
            )
            .remove(0)
        };
        let proxy = window().into_observation(&account, "device-1", NOW_MS);
        let tagged = window().into_observation_tagged(&account, "device-1", NOW_MS, "a-tag");
        assert_eq!(
            proxy.values.source_detail.as_deref(),
            Some("anthropic-ratelimit-unified")
        );
        assert_eq!(tagged.values.source_detail.as_deref(), Some("a-tag"));
        let mut retagged = tagged.clone();
        retagged.values.source_detail = proxy.values.source_detail.clone();
        retagged.values.observation_id = proxy.values.observation_id.clone();
        assert_eq!(retagged, proxy);
    }

    #[test]
    fn reset_times_parse_as_epoch_or_rfc3339() {
        assert_eq!(parse_reset_time_ms("1760000000"), Some(1_760_000_000_000));
        assert_eq!(parse_reset_time_ms("1760000000.5"), Some(1_760_000_000_500));
        assert_eq!(
            parse_reset_time_ms("1760000000000"),
            Some(1_760_000_000_000)
        );
        assert_eq!(parse_reset_time_ms("-1"), None);
        assert_eq!(parse_reset_time_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_reset_time_ms("2025-10-09T08:53:20Z"),
            Some(1_760_000_000_000)
        );
        assert_eq!(
            parse_reset_time_ms("2025-10-09T10:53:20.123456+02:00"),
            Some(1_760_000_000_123)
        );
        assert_eq!(
            parse_reset_time_ms("2025-10-09t08:53:20.1z"),
            Some(1_760_000_000_100)
        );
        assert_eq!(
            parse_reset_time_ms("2024-02-29T00:00:00-00:30"),
            Some(1_709_166_600_000)
        );
        for bad in [
            "2025-02-29T00:00:00Z",
            "2025-13-01T00:00:00Z",
            "2025-10-09T24:00:00Z",
            "2025-10-09T08:53:60Z",
            "2025-10-09T08:53:20",
            "2025-10-09T08:53:20.Z",
            "2025-10-09T08:53:20+0200",
            "2025-10-09",
            "soon",
        ] {
            assert_eq!(parse_reset_time_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn go_durations_parse() {
        assert_eq!(parse_go_duration("1s"), Some(Duration::from_secs(1)));
        assert_eq!(parse_go_duration("6m0s"), Some(Duration::from_secs(360)));
        assert_eq!(parse_go_duration("250ms"), Some(Duration::from_millis(250)));
        assert_eq!(
            parse_go_duration("1h2m3.5s"),
            Some(Duration::from_secs_f64(3723.5))
        );
        assert_eq!(parse_go_duration("12"), None);
        assert_eq!(parse_go_duration("1x"), None);
        assert_eq!(parse_go_duration(""), None);
        // Beyond `Duration`'s range: refused, never a panic.
        assert_eq!(parse_go_duration("99999999999999999999999h"), None);
        assert_eq!(
            parse_limit_headers(
                LimitProvider::OpenAiApi,
                [
                    ("x-ratelimit-remaining-requests", "0"),
                    ("x-ratelimit-reset-requests", "99999999999999999999999h"),
                ],
                NOW_MS,
            )[0]
            .reset_at_ms,
            None
        );
    }

    /// Unified labels this table does not know (Claude Code 2.1.300 also
    /// receives `-slow-*` and `-grace-*` headers) are recorded as `other`
    /// windows, but a full utilization does not make them `limited`: only a
    /// provider status does. A `-slow-status` value is not a limit status.
    #[test]
    fn unknown_unified_labels_take_their_status_from_the_provider_only() {
        let reset = secs_from_now(86_400);
        let windows = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-slow-budget-utilization", "1"),
                ("anthropic-ratelimit-unified-slow-budget-reset", &reset),
                (
                    "anthropic-ratelimit-unified-slow-status",
                    "budget_exhausted",
                ),
                ("anthropic-ratelimit-unified-grace-5h-utilization", "0.4"),
                ("anthropic-ratelimit-unified-other_cap-utilization", "1"),
                ("anthropic-ratelimit-unified-other_cap-status", "rejected"),
                ("anthropic-ratelimit-unified-other_cap-reset", &reset),
            ],
        );
        let slow_budget = window(&windows, WindowKind::Other, "slow-budget");
        assert_close(slow_budget.used_percent, 100.0);
        assert_eq!(slow_budget.status, WindowStatus::Unknown);
        assert_eq!(
            window(&windows, WindowKind::Other, "grace-5h").status,
            WindowStatus::Unknown
        );
        assert_eq!(
            window(&windows, WindowKind::Other, "other_cap").status,
            WindowStatus::Limited
        );
        // `slow-status` alone carries no window.
        assert!(
            !windows.iter().any(|window| window.scope == "slow"),
            "{windows:#?}"
        );
        assert_eq!(windows.len(), 3, "{windows:#?}");
    }

    /// An out-of-range utilization is refused, but an explicit `rejected`
    /// keeps its window (without a share), so a refusal is never lost.
    #[test]
    fn a_rejected_window_survives_an_out_of_range_utilization() {
        let reset = secs_from_now(600);
        let windows = parse(
            LimitProvider::Anthropic,
            &[
                ("anthropic-ratelimit-unified-5h-utilization", "100"),
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", &reset),
                ("anthropic-ratelimit-unified-7d-utilization", "40"),
                ("anthropic-ratelimit-unified-7d-status", "allowed"),
            ],
        );
        assert_eq!(windows.len(), 1, "{windows:#?}");
        let five_hour = window(&windows, WindowKind::Rolling5h, "");
        assert_eq!(five_hour.used_percent, None);
        assert_eq!(five_hour.status, WindowStatus::Limited);
        assert_eq!(five_hour.reset_at_ms, Some((NOW_MS / 1000 + 600) * 1000));
    }
}

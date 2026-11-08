// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prompt-cache WARMTH estimate of a stopped session: when its cached
//! prefix is expected to expire, how far that can be trusted, and how much
//! expiry would add to the next turn.
//!
//! `specs/Inbox-Prioritization.md` § "Cache Warmth" is the governing spec.
//! [`warmth`] is a pure function of the session's observations, the surface
//! catalog ([`SurfaceCatalog`]), the price table and the current time; the
//! REST server, the Manager and the TUI all call it, so they cannot disagree.
//!
//! The estimate, step by step:
//!
//! 1. **Anchor.** The start of the last session-tied request: the provider
//!    refreshes an entry when it processes the prompt. Requests with
//!    `is_session_tied = false` (titles, summaries, subagents, forks) run on
//!    their own prefixes and are never anchors.
//! 2. **Surface.** The catalog row the session's host, model, agent, account
//!    and the anchor request's own cache directives identify.
//! 3. **Lifetime.** The anchor request's directive (Anthropic
//!    `cache_control.ttl`, OpenAI and Kimi `prompt_cache_options.ttl`), else a
//!    lifetime fitted from (idle gap, hit) samples on a `learned` surface, else
//!    the row's default; capped by the row's maximum. A Claude Code
//!    subscription drawing on usage credits is identified as the 5-minute row,
//!    whose rule makes the plan, not the directive, decide.
//! 4. **Deadline.** Sliding: anchor + lifetime. Fixed (Gemini `CachedContent`):
//!    the provider's `expireTime`, else the first use of the cache + lifetime;
//!    reads do not move it. Claude Code's idle compaction of a large 1-hour
//!    session, and any model, effort, tool-set or agent-version change or
//!    compaction after the anchor, bring it forward.
//! 5. **State.** `cold` past the deadline or after an invalidation, `expiring`
//!    within the reach margin of it, `warm` before; `neutral` on surfaces that
//!    do not bill by token; `unknown` when the anchor or the surface cannot be
//!    determined. A `capacity` surface (llama.cpp, vLLM, LM Studio) has no
//!    deadline: warm until another session used the same model on the server.
//! 6. **Stake.** `prefix_tokens × (cold − warm multiplier)` from the price
//!    table, in base-input-token equivalents; expected prefill seconds on local
//!    inference; none on neutral surfaces or for unpriced models. It is an
//!    internal ranking weight and is never shown.
//!
//! Without a captured session-tied request the estimate falls back to the
//! session's ACTIVITY ([`ActivityAnchor`]): anchored at its last activity
//! event, on the row its configured host and model identify, the row's
//! lifetime less the catalog's `activity_margin_secs`, confidence at most
//! `estimated`, source `activity`.
//!
//! Prefix tracking reuses [`CacheClassifier`]: whether the anchor's prefix was
//! stored at all is the classifier's answer (an explicit breakpoint the
//! provider billed nothing for, or an implicit prompt below the provider's
//! cacheable minimum, leaves nothing to keep warm).

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use ah_domain_types::AgentSoftware;

use crate::classify::CacheClassifier;
use crate::observation::{CacheObservation, ObservationDecoder};
use crate::prices::PriceTable;
use crate::prompt::{self, parse_ttl_secs};
use crate::surfaces::{
    AgentVersion, AuthMode, Expiry, PlanState, RequestCaching, SurfaceCatalog, SurfaceCost,
    SurfaceId, SurfaceKey, SurfaceRow, TimerClass, surface_model_id,
};
use crate::usage::{UsageBreakdown, UsageDialect};

/// Learned lifetimes are fitted only from this many (gap, hit) samples of one
/// surface and model; below it the catalog default applies.
pub const MIN_LEARNED_SAMPLES: usize = 20;

/// The reach margin for lifetimes up to [`SHORT_LIFETIME_SECS`] ...
pub const SHORT_REACH_MARGIN_SECS: u64 = 60;
/// ... and for longer ones (`specs/Inbox-Prioritization.md` § "Order").
pub const LONG_REACH_MARGIN_SECS: u64 = 180;
/// The lifetime up to which the short reach margin applies (10 minutes).
pub const SHORT_LIFETIME_SECS: u64 = 600;

/// The estimate's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarmthState {
    /// The deadline is ahead by more than the reach margin.
    Warm,
    /// The deadline is ahead by less than the reach margin.
    Expiring,
    /// The deadline has passed, an event invalidated the prefix, or nothing
    /// was cached.
    Cold,
    /// The surface does not bill by token: timing changes nothing paid.
    Neutral,
    /// The surface or the anchor cannot be determined.
    Unknown,
}

/// How far the deadline can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarmthConfidence {
    Exact,
    Estimated,
    Learned,
}

/// Where the deadline came from, in the spec's order of precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarmthSource {
    /// The agent reported its cache (Claude Code's status line).
    Agent,
    /// The provider reported the expiry (Gemini `expireTime`).
    Provider,
    /// The captured requests: their directives, or the surface default.
    Capture,
    /// A lifetime fitted from observed (idle gap, hit) pairs.
    Learned,
    /// Only the session's activity events (no capture).
    Activity,
}

/// What expiry adds to the next turn. Internal: never shown to the user.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stake {
    /// Token-billed surfaces, in base-input-token equivalents.
    TokenEquivalents(u64),
    /// Local inference: the expected prefill time of the prefix.
    PrefillSeconds(f64),
}

/// The estimate for one session. Deliberately not `Serialize`: it carries
/// the stake, which must never reach a client; a REST shape is built from it.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheWarmth {
    pub state: WarmthState,
    /// When the cached prefix is expected to expire (or was invalidated).
    pub deadline: Option<DateTime<Utc>>,
    pub confidence: WarmthConfidence,
    /// The catalog row; `None` when no row describes the session.
    pub surface: Option<SurfaceId>,
    pub ttl_secs: Option<u64>,
    /// The start of the last session-tied request.
    pub anchor: Option<DateTime<Utc>>,
    /// The anchor request's whole prompt: cache reads, writes and uncached input.
    pub prefix_tokens: Option<u64>,
    pub stake: Option<Stake>,
    /// `None` when there is nothing to estimate from.
    pub source: Option<WarmthSource>,
}

/// The prefix-identity facts of one request that the fingerprint chain does
/// not cover: the reasoning settings and the tool set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestShape {
    /// The request's reasoning settings, canonically serialised (`thinking`
    /// and `output_config.effort` on Anthropic, `reasoning` or
    /// `reasoning_effort` on OpenAI, `generationConfig.thinkingConfig` on
    /// Gemini); `None` when it set none.
    pub effort: Option<String>,
    /// The fingerprint of the request's tool definitions; `None` without tools.
    pub tools_fingerprint: Option<String>,
}

impl RequestShape {
    /// Read the shape from a request body.
    pub fn from_request(dialect: UsageDialect, request: &Value) -> Self {
        let root = prompt::request_root(dialect, request);
        let mut effort = Map::new();
        let mut take = |name: &str, value: Option<&Value>| {
            if let Some(value) = value.filter(|value| !value.is_null()) {
                effort.insert(name.to_string(), value.clone());
            }
        };
        take("thinking", root.get("thinking"));
        take(
            "output_config.effort",
            root.get("output_config").and_then(|config| config.get("effort")),
        );
        take("reasoning", root.get("reasoning"));
        take("reasoning_effort", root.get("reasoning_effort"));
        take(
            "generationConfig.thinkingConfig",
            root.get("generationConfig").and_then(|config| config.get("thinkingConfig")),
        );
        let effort = (!effort.is_empty()).then(|| {
            let mut bytes = Vec::new();
            prompt::canonical(&Value::Object(effort), &mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        });
        // The same hash chain as the prefix fingerprint, seeded without a
        // model: a tool-set change is independent of a model change.
        let tools_fingerprint = root
            .get("tools")
            .and_then(Value::as_array)
            .filter(|tools| !tools.is_empty())
            .and_then(|tools| prompt::fingerprint_chain(dialect, "", tools).pop());
        Self {
            effort,
            tools_fingerprint,
        }
    }
}

/// One captured LLM request of the session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedRequest {
    /// When the request started (the provider refreshes on the prompt).
    pub started_at: DateTime<Utc>,
    /// `LlmRequest.is_session_tied`: whether it extends the main conversation.
    pub is_session_tied: bool,
    pub model: String,
    /// The request-side cache observation, when the capture saw the body.
    pub observation: Option<CacheObservation>,
    /// The tokens the provider billed.
    pub usage: UsageBreakdown,
    pub shape: RequestShape,
    /// The agent version that sent it, when known.
    pub agent_version: Option<String>,
}

/// Something that happened in the session after a request, which the next
/// turn's prefix depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChangeKind {
    /// The model the next turn will use.
    Model(String),
    /// The reasoning settings the next turn will use ([`RequestShape::effort`]).
    Effort(Option<String>),
    /// The tool set the next turn will offer ([`RequestShape::tools_fingerprint`]).
    ToolSet(Option<String>),
    /// The agent was upgraded or downgraded.
    AgentVersion(String),
    /// The conversation was compacted.
    Compacted,
}

/// A timed [`SessionChangeKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionChange {
    pub at: DateTime<Utc>,
    pub kind: SessionChangeKind,
}

/// The session's provider and account, which its requests do not carry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionContext {
    /// The provider host (`api.anthropic.com`, `localhost:11434`).
    pub host: String,
    pub agent: Option<AgentSoftware>,
    /// Used when a request does not carry its own version.
    pub agent_version: Option<String>,
    pub auth: Option<AuthMode>,
    /// The account's plan product, where the provider sells several.
    pub plan: Option<String>,
    /// From the account's overage window ([`PlanState::from_usage_credits`]).
    pub plan_state: PlanState,
}

/// One observed (idle gap before a request, whether it hit) pair, from any
/// session of the installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GapSample {
    pub surface: SurfaceId,
    pub model: String,
    pub gap_secs: u64,
    pub hit: bool,
}

/// The time a user needs to read an item and answer it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReachMargin {
    /// 60 seconds for lifetimes of 10 minutes or less, 3 minutes for longer.
    #[default]
    Auto,
    /// A configured margin.
    Fixed(u64),
}

impl ReachMargin {
    /// The margin for a cache of `lifetime_secs`.
    pub fn secs_for(self, lifetime_secs: u64) -> u64 {
        match self {
            Self::Auto if lifetime_secs <= SHORT_LIFETIME_SECS => SHORT_REACH_MARGIN_SECS,
            Self::Auto => LONG_REACH_MARGIN_SECS,
            Self::Fixed(secs) => secs,
        }
    }
}

/// The state at `now` of a cached prefix that expires at `deadline`:
/// `cold` once the deadline has passed, `expiring` while less than the reach
/// margin for a `lifetime_secs` cache is left, `warm` before. The one
/// definition of that boundary, shared by [`warmth`] and by the inbox
/// selector, which re-reads an estimate's state at its own `now`.
pub fn deadline_state(
    deadline: DateTime<Utc>,
    lifetime_secs: u64,
    margin: ReachMargin,
    now: DateTime<Utc>,
) -> WarmthState {
    if now >= deadline {
        WarmthState::Cold
    } else if deadline - now < seconds(margin.secs_for(lifetime_secs)) {
        WarmthState::Expiring
    } else {
        WarmthState::Warm
    }
}

/// The activity-only source (`specs/Inbox-Prioritization.md` § "Sources, in
/// order of precedence", item 5): what is known of a session whose LLM
/// traffic was not captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityAnchor {
    /// The timestamp of the session's last agent activity event before its
    /// turn ended. Later than the true anchor (the start of the turn's last
    /// request) by about that request's generation time, which the catalog's
    /// `activity_margin_secs` takes back.
    pub at: DateTime<Utc>,
    /// The model the session runs, from its configuration (no request says).
    pub model: String,
}

/// What the agent itself reported about its main conversation's cache:
/// Claude Code's status-line `prompt_cache` object (2.1.251 and later,
/// <https://code.claude.com/docs/en/statusline#prompt-cache-fields>).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCacheReport {
    /// When the agent reported it (when its status line ran).
    pub reported_at: DateTime<Utc>,
    /// `prompt_cache.warm`: the cached prefix is still within its lifetime.
    pub warm: bool,
    /// `prompt_cache.ttl` (`"5m"`, `"1h"`) in seconds.
    pub ttl_secs: Option<u64>,
    /// `prompt_cache.expires_at`: when the prefix goes cold; absent when the
    /// last response reported no cache tokens.
    pub expires_at: Option<DateTime<Utc>>,
    /// `prompt_cache.recache_tokens_if_cold`: what a cold resume re-caches.
    pub recache_tokens_if_cold: Option<u64>,
}

/// Everything known about one session that bears on its cache.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionObservations {
    pub context: SessionContext,
    /// Used only when no session-tied request was captured: captured traffic
    /// always outranks activity.
    pub activity: Option<ActivityAnchor>,
    /// The session's requests in the order they were made; auxiliary ones
    /// included (their observations are delta-encoding bases).
    pub requests: Vec<ObservedRequest>,
    pub changes: Vec<SessionChange>,
    /// An explicit cache's reported expiry (Gemini `expireTime`).
    pub provider_expiry: Option<DateTime<Utc>>,
    /// The agent's last report of its main conversation's cache (Claude
    /// Code's status line), which outranks every other source while it is
    /// newer than the session's last main-conversation request.
    pub agent_report: Option<AgentCacheReport>,
    /// Capacity surfaces: the last time ANOTHER session used the same model
    /// on the same server, when that is known.
    pub capacity_last_foreign_use: Option<DateTime<Utc>>,
    /// Local inference: the observed prefill rate.
    pub prefill_tokens_per_sec: Option<f64>,
    /// Installation-wide samples for `learned` surfaces.
    pub gap_samples: Vec<GapSample>,
    pub reach_margin: ReachMargin,
}

/// The lifetime fitted from `samples` of `surface` and `model`: the largest
/// idle gap at which a hit is still predicted, chosen to misclassify as few
/// samples as possible (ties go to the shorter lifetime: predicting a hit
/// that misses is the costlier error). `None` with fewer than
/// [`MIN_LEARNED_SAMPLES`] samples.
pub fn fit_learned_lifetime(
    samples: &[GapSample],
    surface: &SurfaceId,
    model: &str,
) -> Option<u64> {
    let model = surface_model_id(model);
    let mut relevant: Vec<(u64, bool)> = samples
        .iter()
        .filter(|sample| &sample.surface == surface && surface_model_id(&sample.model) == model)
        .map(|sample| (sample.gap_secs, sample.hit))
        .collect();
    if relevant.len() < MIN_LEARNED_SAMPLES {
        return None;
    }
    relevant.sort_unstable();
    // Threshold T predicts "hit" for gaps <= T. Sweep T over 0 and every
    // sampled gap; errors(T) = misses at or below T + hits above T.
    let total_hits = relevant.iter().filter(|(_, hit)| *hit).count();
    let errors_at_zero_threshold =
        relevant.iter().filter(|(gap, hit)| if *gap == 0 { !hit } else { *hit }).count();
    let mut best = (errors_at_zero_threshold, 0u64);
    let (mut misses_below, mut hits_below) = (0usize, 0usize);
    let mut index = 0;
    while index < relevant.len() {
        let gap = relevant[index].0;
        while index < relevant.len() && relevant[index].0 == gap {
            if relevant[index].1 {
                hits_below += 1;
            } else {
                misses_below += 1;
            }
            index += 1;
        }
        let errors = misses_below + (total_hits - hits_below);
        if errors < best.0 {
            best = (errors, gap);
        }
    }
    Some(best.1)
}

/// What the anchor request asked of the cache.
fn request_caching(observation: &CacheObservation) -> RequestCaching {
    let directives = &observation.directives;
    let explicit = !directives.breakpoints.is_empty()
        || directives.automatic.is_some()
        || directives.cached_content.is_some()
        || directives.prompt_cache_mode.as_deref() == Some("explicit");
    if explicit {
        RequestCaching::Explicit
    } else {
        RequestCaching::Implicit
    }
}

/// The lifetime the request itself states, if any.
///
/// - Anthropic: the lifetime of the deepest explicit cache point (its
///   `cache_control.ttl`, or the API's documented 5-minute default for a
///   marker without one; [`prompt::cache_points`] applies both).
/// - OpenAI dialects (OpenAI, Kimi): `prompt_cache_options.ttl`. Retention
///   (`24h`) is a maximum, not a lifetime, and identifies the surface instead.
/// - Gemini: an explicit cache's TTL lives on the `CachedContent` resource,
///   not on the request.
fn stated_lifetime_secs(observation: &CacheObservation) -> Option<u64> {
    match observation.dialect {
        UsageDialect::AnthropicMessages | UsageDialect::Unknown => observation
            .cache_points
            .iter()
            .filter(|point| point.explicit)
            .max_by_key(|point| point.block_index)
            .map(|point| point.lifetime_secs),
        UsageDialect::OpenAiChatCompletions | UsageDialect::OpenAiResponses => {
            observation.directives.prompt_cache_ttl.as_deref().and_then(parse_ttl_secs)
        }
        UsageDialect::GeminiGenerateContent => None,
    }
}

fn seconds(secs: u64) -> Duration {
    Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX / 4))
}

/// The confidence a row's timer class gives.
fn class_confidence(class: TimerClass) -> WarmthConfidence {
    match class {
        TimerClass::Exact | TimerClass::Neutral => WarmthConfidence::Exact,
        TimerClass::Estimated | TimerClass::Capacity => WarmthConfidence::Estimated,
        TimerClass::Learned => WarmthConfidence::Learned,
    }
}

/// The stake of a token-billed prefix: `prefix × (cold − warm)` multipliers
/// of the base input rate, the cold one being the write multiplier of the
/// lifetime tier the session uses. `None` for an unpriced model.
fn token_stake(
    prices: &PriceTable,
    model: &str,
    prefix_tokens: u64,
    lifetime_secs: Option<u64>,
    at: DateTime<Utc>,
) -> Option<Stake> {
    let rates = prices.rates(model, prefix_tokens, Some(at.date_naive()))?;
    if !(rates.input.is_finite() && rates.input > 0.0) {
        return None;
    }
    let write = match lifetime_secs {
        Some(3600) => rates.cache_write_1h,
        Some(300) => rates.cache_write_5m,
        _ => rates.cache_write_default,
    };
    let delta = (write - rates.cache_read) / rates.input;
    let stake = (prefix_tokens as f64 * delta).round();
    (stake.is_finite() && stake >= 0.0).then_some(Stake::TokenEquivalents(stake as u64))
}

/// The time the anchor's prefix was invalidated by a change after it, if the
/// next turn's prefix no longer matches it. A change reverted before `now`
/// (a model switched and switched back) invalidates nothing; a compaction
/// always does.
fn invalidated_at(
    anchor: &ObservedRequest,
    anchor_version: Option<&str>,
    changes: &[SessionChange],
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let mut later: Vec<&SessionChange> = changes
        .iter()
        .filter(|change| change.at > anchor.started_at && change.at <= now)
        .collect();
    later.sort_by_key(|change| change.at);

    let mut model = surface_model_id(&anchor.model);
    let mut effort = anchor.shape.effort.clone();
    let mut tools = anchor.shape.tools_fingerprint.clone();
    let mut version = anchor_version.and_then(AgentVersion::parse);
    let anchor_model = model.clone();
    let anchor_version_parsed = version.clone();
    let mut last_change = None;
    for change in later {
        match &change.kind {
            SessionChangeKind::Compacted => return Some(change.at),
            SessionChangeKind::Model(next) => model = surface_model_id(next),
            SessionChangeKind::Effort(next) => effort.clone_from(next),
            SessionChangeKind::ToolSet(next) => tools.clone_from(next),
            SessionChangeKind::AgentVersion(next) => version = AgentVersion::parse(next),
        }
        last_change = Some(change.at);
    }
    let differs = model != anchor_model
        || effort != anchor.shape.effort
        || tools != anchor.shape.tools_fingerprint
        || version != anchor_version_parsed;
    if differs { last_change } else { None }
}

/// The estimate for one session at `now`: the agent's own report while it
/// is current (`specs/Inbox-Prioritization.md` § "Sources, in order of
/// precedence", item 1), otherwise what the provider, the captured traffic,
/// the learned lifetimes or the activity say.
pub fn warmth(
    observations: &SessionObservations,
    catalog: &SurfaceCatalog,
    prices: &PriceTable,
    now: DateTime<Utc>,
) -> CacheWarmth {
    let estimate = observed_warmth(observations, catalog, prices, now);
    match current_agent_report(observations) {
        Some(report) => agent_reported(estimate, report, observations.reach_margin, now),
        None => estimate,
    }
}

/// The agent's report, unless the session made a main-conversation request
/// after it: that request's cache is one the report does not describe, and
/// the captured traffic speaks for it until the agent reports again.
fn current_agent_report(observations: &SessionObservations) -> Option<&AgentCacheReport> {
    let report = observations.agent_report.as_ref()?;
    let last_request = observations
        .requests
        .iter()
        .filter(|request| request.is_session_tied)
        .map(|request| request.started_at)
        .max();
    last_request
        .is_none_or(|started| report.reported_at >= started)
        .then_some(report)
}

/// `estimate` with the agent's report in place of its timing: the report's
/// `expires_at` is the deadline, exact. What the report does not say (the
/// surface, the stake) stays the observed estimate's. A surface whose timing
/// changes nothing paid stays `neutral`.
fn agent_reported(
    estimate: CacheWarmth,
    report: &AgentCacheReport,
    margin: ReachMargin,
    now: DateTime<Utc>,
) -> CacheWarmth {
    if estimate.state == WarmthState::Neutral {
        return estimate;
    }
    let ttl_secs = report.ttl_secs.or(estimate.ttl_secs);
    let state = match (report.warm, report.expires_at) {
        (true, Some(deadline)) => deadline_state(deadline, ttl_secs.unwrap_or(0), margin, now),
        // Not warm, or no cache tokens in the last response: nothing cached.
        _ => WarmthState::Cold,
    };
    let anchor = match (report.expires_at, ttl_secs) {
        (Some(deadline), Some(ttl)) => Some(deadline - seconds(ttl)),
        _ => estimate.anchor,
    };
    CacheWarmth {
        state,
        deadline: report.expires_at,
        confidence: WarmthConfidence::Exact,
        ttl_secs,
        anchor,
        prefix_tokens: report.recache_tokens_if_cold.or(estimate.prefix_tokens),
        source: Some(WarmthSource::Agent),
        ..estimate
    }
}

/// The estimate from everything but the agent's report.
fn observed_warmth(
    observations: &SessionObservations,
    catalog: &SurfaceCatalog,
    prices: &PriceTable,
    now: DateTime<Utc>,
) -> CacheWarmth {
    let unknown = CacheWarmth {
        state: WarmthState::Unknown,
        deadline: None,
        confidence: WarmthConfidence::Estimated,
        surface: None,
        ttl_secs: None,
        anchor: None,
        prefix_tokens: None,
        stake: None,
        source: None,
    };
    let Some(anchor_index) =
        observations.requests.iter().rposition(|request| request.is_session_tied)
    else {
        return match &observations.activity {
            Some(activity) => activity_warmth(observations, activity, catalog, now, unknown),
            None => unknown,
        };
    };
    let anchor = &observations.requests[anchor_index];
    let prefix_tokens = Some(anchor.usage.prompt()).filter(|tokens| *tokens > 0);
    let context = &observations.context;
    let anchor_version = anchor.agent_version.as_deref().or(context.agent_version.as_deref());

    let key = SurfaceKey {
        host: context.host.clone(),
        model: anchor.model.clone(),
        agent: context.agent,
        agent_version: anchor_version.map(str::to_string),
        auth: context.auth,
        plan: context.plan.clone(),
        plan_state: context.plan_state,
        request_caching: anchor.observation.as_ref().map(request_caching),
        retention: anchor.observation.as_ref().map(|observation| {
            observation
                .directives
                .prompt_cache_retention
                .as_deref()
                .unwrap_or("none")
                .to_ascii_lowercase()
        }),
    };
    let Some(identified) = catalog.identify(&key) else {
        return CacheWarmth {
            anchor: Some(anchor.started_at),
            prefix_tokens,
            ..unknown
        };
    };
    let row: &SurfaceRow = identified.row;
    let base = CacheWarmth {
        surface: Some(row.id.clone()),
        anchor: Some(anchor.started_at),
        prefix_tokens,
        confidence: class_confidence(row.timer_class),
        ..unknown
    };

    if row.timer_class == TimerClass::Neutral {
        return CacheWarmth {
            state: WarmthState::Neutral,
            source: Some(WarmthSource::Capture),
            ..base
        };
    }

    // Replay every request through the classifier (auxiliary ones too: their
    // observations are delta bases), and keep the anchor's decoded chain.
    let mut classifier = CacheClassifier::new();
    let mut decoder = ObservationDecoder::new();
    let mut anchor_chain = None;
    for (index, request) in observations.requests.iter().enumerate() {
        classifier.observe(
            request.started_at,
            request.observation.as_ref(),
            &request.usage,
        );
        if let Some(observation) = &request.observation {
            let chain = decoder.decode(observation).ok();
            if index == anchor_index {
                anchor_chain = chain;
            }
        }
    }
    let provider_touched = anchor.usage.cache_read > 0 || anchor.usage.cache_write() > 0;
    let classifier_stored = match (&anchor.observation, &anchor_chain) {
        (Some(observation), Some(chain)) => observation
            .cache_points
            .iter()
            .max_by_key(|point| point.block_index)
            .and_then(|point| chain.get(point.block_index))
            .is_some_and(|fingerprint| classifier.predicted_expiry(fingerprint).is_some()),
        _ => false,
    };
    // A local server keeps the KV cache of every prompt it served.
    let cached = row.cost == SurfaceCost::Latency || provider_touched || classifier_stored;

    // The stake of the lifetime tier the session uses (resolved below).
    let stake_for = |lifetime: Option<u64>| -> Option<Stake> {
        let tokens = prefix_tokens?;
        match row.cost {
            SurfaceCost::Tokens => {
                token_stake(prices, &anchor.model, tokens, lifetime, anchor.started_at)
            }
            SurfaceCost::Latency => observations
                .prefill_tokens_per_sec
                .filter(|rate| rate.is_finite() && *rate > 0.0)
                .map(|rate| Stake::PrefillSeconds(tokens as f64 / rate)),
            SurfaceCost::None => None,
        }
    };

    if row.timer_class == TimerClass::Capacity {
        // No deadline: warm while no other session has used the model on the
        // server since the anchor; after that the entry may be displaced.
        let displaced = observations
            .capacity_last_foreign_use
            .is_some_and(|used| used > anchor.started_at);
        return CacheWarmth {
            state: if displaced {
                WarmthState::Unknown
            } else {
                WarmthState::Warm
            },
            stake: stake_for(None),
            source: Some(WarmthSource::Capture),
            ..base
        };
    }

    // Lifetime: the request's directive, a learned fit, the row default.
    let stated = identified
        .rule
        .request_ttl_honored
        .then(|| anchor.observation.as_ref().and_then(stated_lifetime_secs))
        .flatten();
    let learned = (row.timer_class == TimerClass::Learned)
        .then(|| fit_learned_lifetime(&observations.gap_samples, &row.id, &anchor.model))
        .flatten();
    let (lifetime, mut source) = match (stated, learned) {
        (Some(stated), _) => (stated, WarmthSource::Capture),
        (None, Some(learned)) => (learned, WarmthSource::Learned),
        // A timed row always has a default (the loader checks it).
        (None, None) => (
            row.default_lifetime_secs.unwrap_or(0),
            WarmthSource::Capture,
        ),
    };
    let lifetime = row.max_lifetime_secs.map_or(lifetime, |max| lifetime.min(max));
    let mut confidence = base.confidence;

    let mut deadline = match row.expiry {
        Expiry::Sliding => anchor.started_at + seconds(lifetime),
        Expiry::Fixed => {
            // Reads do not extend a fixed entry: it lives from its first use
            // (the creation time is not on the wire, so this errs late and the
            // confidence drops to estimated), unless the provider said.
            let name = anchor
                .observation
                .as_ref()
                .and_then(|observation| observation.directives.cached_content.as_deref());
            let first_use = observations.requests[..=anchor_index]
                .iter()
                .filter(|request| request.is_session_tied)
                .find(|request| {
                    request
                        .observation
                        .as_ref()
                        .and_then(|o| o.directives.cached_content.as_deref())
                        == name
                })
                .map_or(anchor.started_at, |request| request.started_at);
            if confidence == WarmthConfidence::Exact {
                confidence = WarmthConfidence::Estimated;
            }
            first_use + seconds(lifetime)
        }
    };
    if let Some(expiry) = observations.provider_expiry {
        deadline = expiry;
        source = WarmthSource::Provider;
        confidence = WarmthConfidence::Exact;
    }

    // Claude Code compacts a large idle 1-hour conversation before expiry.
    if let (Some(compaction), Some(tokens)) = (&row.idle_compaction, prefix_tokens) {
        let version_compacts = match (&compaction.min_agent_version, anchor_version) {
            (Some(min), Some(version)) => {
                AgentVersion::parse(version).is_none_or(|version| &version >= min)
            }
            _ => true,
        };
        if lifetime == compaction.lifetime_secs
            && tokens >= compaction.min_prefix_tokens
            && version_compacts
        {
            let after = (lifetime as f64 * compaction.fraction).round() as u64;
            deadline = deadline.min(anchor.started_at + seconds(after));
        }
    }

    let invalidated = invalidated_at(anchor, anchor_version, &observations.changes, now);
    if let Some(at) = invalidated {
        deadline = deadline.min(at);
    }

    let state = if !cached || invalidated.is_some() {
        WarmthState::Cold
    } else {
        deadline_state(deadline, lifetime, observations.reach_margin, now)
    };
    CacheWarmth {
        state,
        deadline: cached.then_some(deadline),
        confidence,
        ttl_secs: Some(lifetime),
        stake: stake_for(Some(lifetime)),
        source: Some(source),
        ..base
    }
}

/// The confidence an activity-only estimate may claim: at most `estimated`,
/// because its anchor is not the request's ("at most estimated", spec item
/// 5). `learned` is already below it.
fn at_most_estimated(confidence: WarmthConfidence) -> WarmthConfidence {
    match confidence {
        WarmthConfidence::Exact => WarmthConfidence::Estimated,
        other => other,
    }
}

/// The estimate of a session whose traffic was not captured: anchored at its
/// last activity event, on the surface its configured host, model, agent and
/// account identify, with the row's lifetime (a learned fit where the row is
/// `learned`), and the deadline moved earlier by the catalog's activity
/// margin. Nothing is known of the prefix, so there is no stake, no prefix
/// size and no idle-compaction adjustment; whether the provider stored the
/// prefix at all cannot be checked either, so it is assumed stored.
fn activity_warmth(
    observations: &SessionObservations,
    activity: &ActivityAnchor,
    catalog: &SurfaceCatalog,
    now: DateTime<Utc>,
    unknown: CacheWarmth,
) -> CacheWarmth {
    let context = &observations.context;
    let key = SurfaceKey {
        host: context.host.clone(),
        model: activity.model.clone(),
        agent: context.agent,
        agent_version: context.agent_version.clone(),
        auth: context.auth,
        plan: context.plan.clone(),
        plan_state: context.plan_state,
        // No request was seen, so nothing says what it asked of the cache.
        request_caching: None,
        retention: None,
    };
    let Some(identified) = catalog.identify(&key) else {
        return CacheWarmth {
            anchor: Some(activity.at),
            ..unknown
        };
    };
    let row = identified.row;
    let base = CacheWarmth {
        surface: Some(row.id.clone()),
        anchor: Some(activity.at),
        confidence: at_most_estimated(class_confidence(row.timer_class)),
        source: Some(WarmthSource::Activity),
        ..unknown
    };
    match row.timer_class {
        TimerClass::Neutral => {
            return CacheWarmth {
                state: WarmthState::Neutral,
                ..base
            };
        }
        TimerClass::Capacity => {
            let displaced =
                observations.capacity_last_foreign_use.is_some_and(|used| used > activity.at);
            return CacheWarmth {
                state: if displaced {
                    WarmthState::Unknown
                } else {
                    WarmthState::Warm
                },
                ..base
            };
        }
        TimerClass::Exact | TimerClass::Estimated | TimerClass::Learned => {}
    }

    let learned = (row.timer_class == TimerClass::Learned)
        .then(|| fit_learned_lifetime(&observations.gap_samples, &row.id, &activity.model))
        .flatten();
    let lifetime = learned.or(row.default_lifetime_secs).unwrap_or(0);
    let lifetime = row.max_lifetime_secs.map_or(lifetime, |max| lifetime.min(max));
    // The margin never puts the deadline before the anchor itself.
    let margin = catalog.activity_margin_secs.min(lifetime);
    let mut deadline = activity.at + seconds(lifetime - margin);
    let (mut source, mut confidence) = (WarmthSource::Activity, base.confidence);
    if let Some(expiry) = observations.provider_expiry {
        // The provider's own expiry outranks every inferred deadline.
        deadline = expiry;
        source = WarmthSource::Provider;
        confidence = WarmthConfidence::Exact;
    }

    // Without the anchor request's shape only the changes that do not need
    // it can invalidate: a compaction, and a switch to another model.
    let anchor_model = surface_model_id(&activity.model);
    let mut model = anchor_model.clone();
    let mut changed_at = None;
    let mut later: Vec<&SessionChange> = observations
        .changes
        .iter()
        .filter(|change| change.at > activity.at && change.at <= now)
        .collect();
    later.sort_by_key(|change| change.at);
    let mut compacted_at = None;
    for change in later {
        match &change.kind {
            SessionChangeKind::Compacted => {
                compacted_at = Some(change.at);
                break;
            }
            SessionChangeKind::Model(next) => {
                model = surface_model_id(next);
                changed_at = Some(change.at);
            }
            SessionChangeKind::Effort(_)
            | SessionChangeKind::ToolSet(_)
            | SessionChangeKind::AgentVersion(_) => {}
        }
    }
    let invalidated = compacted_at.or(changed_at.filter(|_| model != anchor_model));
    if let Some(at) = invalidated {
        deadline = deadline.min(at);
    }

    let state = if invalidated.is_some() {
        WarmthState::Cold
    } else {
        deadline_state(deadline, lifetime, observations.reach_margin, now)
    };
    CacheWarmth {
        state,
        deadline: Some(deadline),
        confidence,
        ttl_secs: Some(lifetime),
        source: Some(source),
        ..base
    }
}

#[cfg(test)]
#[path = "warmth_tests.rs"]
mod tests;

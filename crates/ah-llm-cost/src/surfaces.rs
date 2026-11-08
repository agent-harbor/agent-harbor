// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prompt-cache SURFACE CATALOG: which cache a session's requests land
//! in, how long it lives, and how far a deadline computed from it can be
//! trusted.
//!
//! `specs/Inbox-Prioritization.md` § "Surface identification" specifies it,
//! and its rows mirror the lifetime table of
//! `specs/3rd-Party-Agents/Prompt-Caching.md` § "Cache Lifetime by Surface".
//! The data is `data/cache-surfaces.toml` (compiled in with
//! [`SurfaceCatalog::builtin`]); its header documents every field.
//!
//! A session is identified by a [`SurfaceKey`]: the provider host, the model,
//! the agent and its version, the credentials account's auth mode, plan and
//! plan state, and what the request itself asked for (explicit or implicit
//! caching, OpenAI retention). Each catalog row lists match rules over those
//! dimensions; the loader refuses a catalog in which two rows' rules overlap,
//! so a session matches at most one row and the order of rows never decides
//! anything.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::str::FromStr;

use ah_domain_types::AgentSoftware;
use serde::{Deserialize, Serialize};

use crate::prices::base_model_id;

/// The catalog shipped with this build.
pub const BUILTIN_SURFACE_CATALOG: &str = include_str!("../data/cache-surfaces.toml");

/// The only `schema_version` this code reads.
pub const SURFACE_CATALOG_SCHEMA_VERSION: u32 = 1;

/// The `activity_margin_secs` a catalog that states none gets.
///
/// An activity-only estimate anchors on the session's last activity event,
/// which trails the true anchor (the start of the turn's last request) by
/// that request's generation time; the margin moves the deadline earlier by
/// about that much (`specs/Inbox-Prioritization.md` § "Sources, in order of
/// precedence", item 5).
pub const DEFAULT_ACTIVITY_MARGIN_SECS: u64 = 60;

/// The `retention` values a match rule may name: OpenAI's two
/// `prompt_cache_retention` values and `none` for a request without one.
const RETENTION_VALUES: &[&str] = &["none", "in_memory", "24h"];

/// Errors loading a surface catalog. Every row-level error names the row.
#[derive(Debug, thiserror::Error)]
pub enum SurfaceCatalogError {
    #[error("surface catalog is not valid TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("surface catalog schema_version {found} is not supported (expected {expected})")]
    Schema { found: u32, expected: u32 },
    #[error("surface catalog row `{row}` is invalid: {reason}")]
    InvalidRow { row: String, reason: String },
    #[error(
        "surface catalog rows `{first}` and `{second}` overlap: one session could match both ({detail})"
    )]
    Overlap {
        first: String,
        second: String,
        detail: String,
    },
}

/// A catalog row's identifier (`id`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SurfaceId(pub String);

impl SurfaceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SurfaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How far a deadline on this surface can be trusted (the lifetime table's
/// Class column).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TimerClass {
    /// The lifetime is documented, or the provider reports the expiry.
    Exact,
    /// A typical or minimum lifetime is documented, or follows from rules.
    Estimated,
    /// No lifetime is published; it is fitted from observed hits.
    Learned,
    /// Entries are evicted when space runs out, not after a time.
    Capacity,
    /// What the user pays does not depend on timing.
    Neutral,
}

/// Whether a read restarts the lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Expiry {
    /// Each request that reads the prefix restarts its lifetime.
    Sliding,
    /// The entry expires at a fixed time; reads do not extend it.
    Fixed,
}

/// What a cold resume costs on the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceCost {
    /// Billed input tokens: the stake is in base-input-token equivalents.
    Tokens,
    /// Only prefill time (local inference): the stake is in seconds.
    Latency,
    /// Request-, task- or seat-billed: timing changes nothing the user pays.
    None,
}

/// How the prefix gets cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mechanism {
    ExplicitBreakpoints,
    ImplicitPrefix,
    CachedContent,
    Router,
    Quota,
    LocalKv,
}

/// Whether a fork's turn keeps the stopped parent's cache warm
/// (`docs/research/Prompt-Cache-Lifetimes/Fork-Keep-Warm.md` § "Verdict").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForkKeepWarm {
    Confirmed,
    Expected,
    Unreliable,
    NotPossible,
    Unknown,
    NotApplicable,
}

/// The credentials account's authentication mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    Subscription,
    ApiKey,
}

/// Where a subscription account stands against its plan, read from the
/// account's rate-limit state.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum PlanState {
    /// Nothing says either way (no rate-limit observation, or an API key).
    #[default]
    Unknown,
    /// Within the plan's included usage.
    WithinPlan,
    /// The plan's usage is spent and requests draw on usage credits.
    UsageCredits,
}

impl PlanState {
    /// The plan state the account's usage-credits signal implies:
    /// `on_credits` is whether the account draws on usage credits (its
    /// `overage` window allows while a plan window is spent, see
    /// `ah_credentials::LimitSnapshotSource::draws_on_usage_credits`), `None`
    /// when its overage window was never observed.
    pub fn from_usage_credits(on_credits: Option<bool>) -> Self {
        match on_credits {
            Some(true) => Self::UsageCredits,
            Some(false) => Self::WithinPlan,
            None => Self::Unknown,
        }
    }
}

/// What a request asked of the cache, read from its own directives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestCaching {
    /// The request placed cache markers or named a cache resource.
    Explicit,
    /// The request said nothing; the provider caches on its own, or not.
    Implicit,
}

/// An agent version, compared component by component (`2.1.286`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AgentVersion(Vec<u64>);

impl AgentVersion {
    /// Parse the leading dotted number of a version string: `2.1.286`,
    /// `v2.1.286`, `2.1.286 (Claude Code)`. `None` when it has none.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let numeric: String =
            text.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        let parts = numeric
            .split('.')
            .filter(|part| !part.is_empty())
            .map(|part| part.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()?;
        (!parts.is_empty()).then_some(Self(parts))
    }

    /// The component at `index`, zero past the end (`2.1` == `2.1.0`).
    fn component(&self, index: usize) -> u64 {
        self.0.get(index).copied().unwrap_or(0)
    }
}

impl Ord for AgentVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let len = self.0.len().max(other.0.len());
        (0..len)
            .map(|index| self.component(index).cmp(&other.component(index)))
            .find(|ordering| ordering.is_ne())
            .unwrap_or(std::cmp::Ordering::Equal)
    }
}

impl PartialOrd for AgentVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl TryFrom<String> for AgentVersion {
    type Error = String;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or_else(|| format!("`{text}` is not a dotted version"))
    }
}

impl From<AgentVersion> for String {
    fn from(version: AgentVersion) -> Self {
        version.0.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
    }
}

/// An agent that compacts an idle conversation before its cache expires
/// (Claude Code 2.1.286+: about 90% of a 1-hour lifetime, for prefixes of
/// 200,000 tokens or more). The compaction time becomes the deadline.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleCompaction {
    /// The first agent version that compacts. A session whose version is not
    /// known is assumed to (the deadline then errs early, not late).
    pub min_agent_version: Option<AgentVersion>,
    pub min_prefix_tokens: u64,
    /// The lifetime at which it happens (only 1-hour caches are compacted).
    pub lifetime_secs: u64,
    /// The fraction of the lifetime after which the idle session is compacted.
    pub fraction: f64,
}

/// A `*` glob, matched case-insensitively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glob(String);

impl Glob {
    fn new(pattern: &str) -> Self {
        Self(pattern.trim().to_ascii_lowercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `text` (already lower-cased) matches.
    fn matches(&self, text: &str) -> bool {
        glob_match(self.0.as_bytes(), text.as_bytes())
    }

    /// Whether some string matches both globs.
    fn overlaps(&self, other: &Self) -> bool {
        globs_intersect(self.0.as_bytes(), other.0.as_bytes())
    }
}

/// `*`-only glob match by backtracking on the last star (linear in practice).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            // Let the last star absorb one more character and retry.
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Whether two `*`-only globs share a matching string.
///
/// Dynamic programming over positions `(i, j)`: a star either matches
/// nothing more (advance past it) or absorbs the other pattern's next symbol
/// (a literal, or the other pattern's own star, whose strings it can cover).
fn globs_intersect(a: &[u8], b: &[u8]) -> bool {
    fn go(
        a: &[u8],
        b: &[u8],
        i: usize,
        j: usize,
        memo: &mut HashMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(&known) = memo.get(&(i, j)) {
            return known;
        }
        let result = match (a.get(i), b.get(j)) {
            (None, None) => true,
            (Some(b'*'), _) => {
                go(a, b, i + 1, j, memo) || (j < b.len() && go(a, b, i, j + 1, memo))
            }
            (_, Some(b'*')) => {
                go(a, b, i, j + 1, memo) || (i < a.len() && go(a, b, i + 1, j, memo))
            }
            (Some(x), Some(y)) => x == y && go(a, b, i + 1, j + 1, memo),
            _ => false,
        };
        memo.insert((i, j), result);
        result
    }
    go(a, b, 0, 0, &mut HashMap::new())
}

/// A set of names: anything, only these, or anything but these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSet<T> {
    Any,
    Only(Vec<T>),
    Except(Vec<T>),
}

impl<T: PartialEq> NameSet<T> {
    /// Whether `value` is in the set. An absent value (no agent known, an
    /// account without a plan product) is in `Any` and in every exclusion
    /// list, never in an inclusion list.
    fn contains(&self, value: Option<&T>) -> bool {
        match (self, value) {
            (Self::Any, _) | (Self::Except(_), None) => true,
            (Self::Only(names), Some(value)) => names.contains(value),
            (Self::Except(names), Some(value)) => !names.contains(value),
            (Self::Only(_), None) => false,
        }
    }

    /// Whether some value is in both sets. The universe is open, so two
    /// exclusion lists always share a value.
    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Any, _) | (_, Self::Any) | (Self::Except(_), Self::Except(_)) => true,
            (Self::Only(a), Self::Only(b)) => a.iter().any(|name| b.contains(name)),
            (Self::Only(only), Self::Except(except)) | (Self::Except(except), Self::Only(only)) => {
                only.iter().any(|name| !except.contains(name))
            }
        }
    }
}

/// Everything the catalog needs to know about a session to identify its
/// surface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SurfaceKey {
    /// The provider host the requests go to, with a port for a local server
    /// (`api.anthropic.com`, `localhost:11434`).
    pub host: String,
    pub model: String,
    pub agent: Option<AgentSoftware>,
    pub agent_version: Option<String>,
    pub auth: Option<AuthMode>,
    /// The account's plan product, where the provider sells several.
    pub plan: Option<String>,
    pub plan_state: PlanState,
    /// What the anchor request asked of the cache; `None` without a capture.
    pub request_caching: Option<RequestCaching>,
    /// The anchor request's OpenAI `prompt_cache_retention` (`none` when it
    /// had none); `None` without a capture.
    pub retention: Option<String>,
}

/// One rule identifying a surface. Every dimension left unset matches
/// anything; a set dimension does not match a key that lacks the value.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchRule {
    pub hosts: Vec<Glob>,
    pub models: Vec<Glob>,
    pub agents: NameSet<AgentSoftware>,
    pub min_agent_version: Option<AgentVersion>,
    pub below_agent_version: Option<AgentVersion>,
    pub auth: Vec<AuthMode>,
    pub plans: NameSet<String>,
    pub plan_states: Vec<PlanState>,
    pub request_caching: Vec<RequestCaching>,
    pub retention: Vec<String>,
    /// Whether the request's own lifetime directive is used. `false` where
    /// the account's plan decides the lifetime (a Claude Code subscription
    /// drawing on usage credits).
    pub request_ttl_honored: bool,
}

fn globs_contain(globs: &[Glob], value: &str) -> bool {
    globs.is_empty() || globs.iter().any(|glob| glob.matches(value))
}

fn globs_overlap(a: &[Glob], b: &[Glob]) -> bool {
    a.is_empty() || b.is_empty() || a.iter().any(|x| b.iter().any(|y| x.overlaps(y)))
}

fn list_contains<T: PartialEq>(list: &[T], value: Option<&T>) -> bool {
    list.is_empty() || value.is_some_and(|value| list.contains(value))
}

fn lists_overlap<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    a.is_empty() || b.is_empty() || a.iter().any(|x| b.contains(x))
}

/// The reasoning-effort variants an OpenAI model id may carry as a slash
/// suffix (`gpt-5.2-codex/high`, as Codex ACP advertises them; the list is
/// `ah_agents::codex::normalize_model_id_for_launch`'s, plus `max`).
const REASONING_EFFORT_SUFFIXES: [&str; 7] =
    ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// The model spelling the catalog matches against, and that a model change
/// compares: the price table's normalisation, so
/// `anthropic.claude-opus-4-5-20251101-v1:0` and `claude-opus-4-5` are one
/// model on both sides, without the decorations that name no other model.
/// A reasoning-effort suffix goes first (the price table's normalisation
/// keeps the last `/` segment, which would make `gpt-5.2-codex/high` the
/// model `high`): an effort change is not a model switch. So does a Bedrock
/// cross-region inference profile's region (`us.anthropic.claude-…`), which
/// serves the same model as `claude-…`.
pub(crate) fn surface_model_id(model: &str) -> String {
    let model = model.trim();
    let model = match model.rsplit_once('/') {
        Some((head, effort))
            if !head.is_empty()
                && REASONING_EFFORT_SUFFIXES
                    .iter()
                    .any(|known| effort.eq_ignore_ascii_case(known)) =>
        {
            head
        }
        _ => model,
    };
    let id = base_model_id(model);
    match id.split_once(".anthropic.") {
        Some((region, rest))
            if !region.is_empty() && region.chars().all(|c| c.is_ascii_alphabetic()) =>
        {
            rest.to_string()
        }
        _ => id,
    }
}

impl MatchRule {
    /// Whether the rule matches `key`.
    pub fn matches(&self, key: &SurfaceKey) -> bool {
        let host = key.host.trim().to_ascii_lowercase();
        let model = surface_model_id(&key.model);
        let version = key.agent_version.as_deref().and_then(AgentVersion::parse);
        let version_ok = match (&self.min_agent_version, &self.below_agent_version) {
            (None, None) => true,
            (min, below) => version.as_ref().is_some_and(|version| {
                min.as_ref().is_none_or(|min| version >= min)
                    && below.as_ref().is_none_or(|below| version < below)
            }),
        };
        let retention = key.retention.as_deref().map(str::to_ascii_lowercase);
        globs_contain(&self.hosts, &host)
            && globs_contain(&self.models, &model)
            && self.agents.contains(key.agent.as_ref())
            && version_ok
            && list_contains(&self.auth, key.auth.as_ref())
            && self.plans.contains(key.plan.as_ref())
            && list_contains(&self.plan_states, Some(&key.plan_state))
            && list_contains(&self.request_caching, key.request_caching.as_ref())
            && list_contains(&self.retention, retention.as_ref())
    }

    /// The first dimension on which the two rules cannot both match, or
    /// `None` when some key matches both.
    fn disjoint_on(&self, other: &Self) -> Option<&'static str> {
        if !globs_overlap(&self.hosts, &other.hosts) {
            return Some("hosts");
        }
        if !globs_overlap(&self.models, &other.models) {
            return Some("models");
        }
        if !self.agents.overlaps(&other.agents) {
            return Some("agents");
        }
        // Version ranges [min, below) are disjoint when one ends at or before
        // the other starts.
        let ends_before = |below: &Option<AgentVersion>, min: &Option<AgentVersion>| matches!((below, min), (Some(below), Some(min)) if below <= min);
        if ends_before(&self.below_agent_version, &other.min_agent_version)
            || ends_before(&other.below_agent_version, &self.min_agent_version)
        {
            return Some("agent versions");
        }
        if !lists_overlap(&self.auth, &other.auth) {
            return Some("auth");
        }
        if !self.plans.overlaps(&other.plans) {
            return Some("plans");
        }
        if !lists_overlap(&self.plan_states, &other.plan_states) {
            return Some("plan states");
        }
        if !lists_overlap(&self.request_caching, &other.request_caching) {
            return Some("request caching");
        }
        if !lists_overlap(&self.retention, &other.retention) {
            return Some("retention");
        }
        None
    }

    /// A human-readable account of the rule, for overlap errors.
    fn describe(&self) -> String {
        let globs = |globs: &[Glob]| globs.iter().map(Glob::as_str).collect::<Vec<_>>().join("|");
        let mut parts = Vec::new();
        if !self.hosts.is_empty() {
            parts.push(format!("hosts {}", globs(&self.hosts)));
        }
        if !self.models.is_empty() {
            parts.push(format!("models {}", globs(&self.models)));
        }
        if self.agents != NameSet::Any {
            parts.push(format!("agents {:?}", self.agents));
        }
        if !self.auth.is_empty() {
            parts.push(format!("auth {:?}", self.auth));
        }
        if parts.is_empty() {
            "any session".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// One catalog row: one row of the lifetime table.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceRow {
    pub id: SurfaceId,
    /// The lifetime table's Surface cell, verbatim.
    pub surface: String,
    pub mechanism: Mechanism,
    pub default_lifetime_secs: Option<u64>,
    pub max_lifetime_secs: Option<u64>,
    pub expiry: Expiry,
    pub timer_class: TimerClass,
    pub cost: SurfaceCost,
    pub fork_keep_warm: ForkKeepWarm,
    /// Repository paths with `#heading` anchors.
    pub evidence: Vec<String>,
    pub idle_compaction: Option<IdleCompaction>,
    pub rules: Vec<MatchRule>,
}

/// A loaded, validated catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceCatalog {
    pub schema_version: u32,
    pub version: String,
    /// How much earlier than `last activity + lifetime` an activity-only
    /// estimate puts the deadline ([`DEFAULT_ACTIVITY_MARGIN_SECS`]).
    pub activity_margin_secs: u64,
    rows: Vec<SurfaceRow>,
}

/// The row a key identified, and the rule that matched it.
#[derive(Debug, Clone, Copy)]
pub struct IdentifiedSurface<'a> {
    pub row: &'a SurfaceRow,
    pub rule: &'a MatchRule,
}

fn default_activity_margin_secs() -> u64 {
    DEFAULT_ACTIVITY_MARGIN_SECS
}

// ---------------------------------------------------------------------------
// The TOML shape. Enum-like fields are read as strings and converted with the
// row's id in hand, so that a bad value is reported against the row it is in
// rather than as a bare TOML error.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCatalog {
    schema_version: u32,
    version: String,
    #[serde(default = "default_activity_margin_secs")]
    activity_margin_secs: u64,
    #[serde(default, rename = "surface")]
    surfaces: Vec<RawRow>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRow {
    id: String,
    surface: String,
    mechanism: String,
    #[serde(default)]
    default_lifetime_secs: Option<u64>,
    #[serde(default)]
    max_lifetime_secs: Option<u64>,
    expiry: String,
    timer_class: String,
    cost: String,
    fork_keep_warm: String,
    #[serde(default)]
    evidence: Vec<String>,
    #[serde(default)]
    idle_compaction: Option<RawIdleCompaction>,
    #[serde(default, rename = "match")]
    rules: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIdleCompaction {
    #[serde(default)]
    min_agent_version: Option<String>,
    min_prefix_tokens: u64,
    lifetime_secs: u64,
    fraction: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    agents: Vec<String>,
    #[serde(default)]
    not_agents: Vec<String>,
    #[serde(default)]
    min_agent_version: Option<String>,
    #[serde(default)]
    below_agent_version: Option<String>,
    #[serde(default)]
    auth: Vec<String>,
    #[serde(default)]
    plans: Vec<String>,
    #[serde(default)]
    not_plans: Vec<String>,
    #[serde(default)]
    plan_states: Vec<String>,
    #[serde(default)]
    request_caching: Vec<String>,
    #[serde(default)]
    retention: Vec<String>,
    #[serde(default)]
    request_ttl: Option<String>,
}

/// Parse a kebab-case enum value through serde, naming the row and field on
/// failure.
fn parse_enum<T: serde::de::DeserializeOwned>(
    row: &str,
    field: &str,
    value: &str,
) -> Result<T, SurfaceCatalogError> {
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(value))
        .map_err(|_| invalid(row, format!("unknown {field} `{value}`")))
}

fn invalid(row: &str, reason: impl Into<String>) -> SurfaceCatalogError {
    SurfaceCatalogError::InvalidRow {
        row: row.to_string(),
        reason: reason.into(),
    }
}

fn parse_version(row: &str, field: &str, text: &str) -> Result<AgentVersion, SurfaceCatalogError> {
    AgentVersion::parse(text)
        .ok_or_else(|| invalid(row, format!("{field} `{text}` is not a version")))
}

fn name_set<T>(
    row: &str,
    field: &str,
    include: &[String],
    exclude: &[String],
    parse: impl Fn(&str) -> Result<T, SurfaceCatalogError>,
) -> Result<NameSet<T>, SurfaceCatalogError> {
    let parse_all =
        |names: &[String]| names.iter().map(|name| parse(name)).collect::<Result<Vec<T>, _>>();
    match (include.is_empty(), exclude.is_empty()) {
        (true, true) => Ok(NameSet::Any),
        (false, true) => Ok(NameSet::Only(parse_all(include)?)),
        (true, false) => Ok(NameSet::Except(parse_all(exclude)?)),
        (false, false) => Err(invalid(
            row,
            format!("a match rule sets both `{field}` and `not_{field}`"),
        )),
    }
}

fn convert_rule(row: &str, raw: &RawRule) -> Result<MatchRule, SurfaceCatalogError> {
    let agent = |name: &str| {
        AgentSoftware::from_str(name).map_err(|error| invalid(row, format!("agent: {error}")))
    };
    let plan = |name: &str| Ok(name.trim().to_ascii_lowercase());
    let retention = raw
        .retention
        .iter()
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            if RETENTION_VALUES.contains(&value.as_str()) {
                Ok(value)
            } else {
                Err(invalid(row, format!("unknown retention `{value}`")))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let request_ttl_honored = match raw.request_ttl.as_deref() {
        None | Some("honored") => true,
        Some("ignored") => false,
        Some(other) => return Err(invalid(row, format!("unknown request_ttl `{other}`"))),
    };
    let rule = MatchRule {
        hosts: raw.hosts.iter().map(|host| Glob::new(host)).collect(),
        models: raw.models.iter().map(|model| Glob::new(model)).collect(),
        agents: name_set(row, "agents", &raw.agents, &raw.not_agents, agent)?,
        min_agent_version: raw
            .min_agent_version
            .as_deref()
            .map(|text| parse_version(row, "min_agent_version", text))
            .transpose()?,
        below_agent_version: raw
            .below_agent_version
            .as_deref()
            .map(|text| parse_version(row, "below_agent_version", text))
            .transpose()?,
        auth: raw
            .auth
            .iter()
            .map(|value| parse_enum(row, "auth mode", value))
            .collect::<Result<_, _>>()?,
        plans: name_set(row, "plans", &raw.plans, &raw.not_plans, plan)?,
        plan_states: raw
            .plan_states
            .iter()
            .map(|value| parse_enum(row, "plan state", value))
            .collect::<Result<_, _>>()?,
        request_caching: raw
            .request_caching
            .iter()
            .map(|value| parse_enum(row, "request caching", value))
            .collect::<Result<_, _>>()?,
        retention,
        request_ttl_honored,
    };
    if rule.hosts.is_empty() && rule.agents == NameSet::Any {
        // A rule pinned to neither a provider nor an agent would claim
        // traffic of every provider at once.
        return Err(invalid(row, "a match rule must name hosts or agents"));
    }
    if let (Some(min), Some(below)) = (&rule.min_agent_version, &rule.below_agent_version) {
        if below <= min {
            return Err(invalid(
                row,
                "below_agent_version must be above min_agent_version",
            ));
        }
    }
    Ok(rule)
}

fn convert_row(raw: &RawRow) -> Result<SurfaceRow, SurfaceCatalogError> {
    let id = raw.id.trim();
    if id.is_empty() {
        return Err(invalid(&raw.surface, "the row has no id"));
    }
    let row = SurfaceRow {
        id: SurfaceId(id.to_string()),
        surface: raw.surface.trim().to_string(),
        mechanism: parse_enum(id, "mechanism", &raw.mechanism)?,
        default_lifetime_secs: raw.default_lifetime_secs,
        max_lifetime_secs: raw.max_lifetime_secs,
        expiry: parse_enum(id, "expiry", &raw.expiry)?,
        timer_class: parse_enum(id, "timer class", &raw.timer_class)?,
        cost: parse_enum(id, "cost", &raw.cost)?,
        fork_keep_warm: parse_enum(id, "fork keep-warm status", &raw.fork_keep_warm)?,
        evidence: raw.evidence.iter().map(|item| item.trim().to_string()).collect(),
        idle_compaction: raw
            .idle_compaction
            .as_ref()
            .map(|compaction| {
                if !(compaction.fraction > 0.0 && compaction.fraction <= 1.0) {
                    return Err(invalid(id, "idle_compaction.fraction must be in (0, 1]"));
                }
                Ok(IdleCompaction {
                    min_agent_version: compaction
                        .min_agent_version
                        .as_deref()
                        .map(|text| parse_version(id, "idle_compaction.min_agent_version", text))
                        .transpose()?,
                    min_prefix_tokens: compaction.min_prefix_tokens,
                    lifetime_secs: compaction.lifetime_secs,
                    fraction: compaction.fraction,
                })
            })
            .transpose()?,
        rules: raw.rules.iter().map(|rule| convert_rule(id, rule)).collect::<Result<_, _>>()?,
    };

    if row.surface.is_empty() {
        return Err(invalid(
            id,
            "the row has no `surface` (the lifetime table's cell)",
        ));
    }
    if row.evidence.is_empty() || row.evidence.iter().any(String::is_empty) {
        return Err(invalid(id, "the row has no evidence"));
    }
    if row.rules.is_empty() {
        return Err(invalid(id, "the row has no match rule"));
    }
    // The class, the cost and the lifetime must tell one story.
    let timed = !matches!(row.timer_class, TimerClass::Neutral | TimerClass::Capacity);
    match (timed, row.default_lifetime_secs) {
        (true, None) => {
            return Err(invalid(id, "a timed surface needs default_lifetime_secs"));
        }
        (false, Some(_)) => {
            return Err(invalid(
                id,
                "a neutral or capacity surface has no default_lifetime_secs",
            ));
        }
        _ => {}
    }
    if (row.timer_class == TimerClass::Neutral) != (row.cost == SurfaceCost::None) {
        return Err(invalid(
            id,
            "a surface is neutral exactly when its cost is `none`",
        ));
    }
    if row.timer_class == TimerClass::Capacity && row.cost != SurfaceCost::Latency {
        return Err(invalid(id, "a capacity surface costs latency"));
    }
    if let (Some(default), Some(max)) = (row.default_lifetime_secs, row.max_lifetime_secs) {
        if default > max {
            return Err(invalid(
                id,
                "default_lifetime_secs exceeds max_lifetime_secs",
            ));
        }
    }
    Ok(row)
}

impl SurfaceCatalog {
    /// The catalog compiled into this build.
    pub fn builtin() -> Result<Self, SurfaceCatalogError> {
        Self::from_toml_str(BUILTIN_SURFACE_CATALOG)
    }

    /// Parse and validate a catalog: every field known, every row with
    /// evidence and a consistent class, and no two rows' rules overlapping.
    pub fn from_toml_str(source: &str) -> Result<Self, SurfaceCatalogError> {
        let raw: RawCatalog = toml::from_str(source)?;
        if raw.schema_version != SURFACE_CATALOG_SCHEMA_VERSION {
            return Err(SurfaceCatalogError::Schema {
                found: raw.schema_version,
                expected: SURFACE_CATALOG_SCHEMA_VERSION,
            });
        }
        let rows = raw.surfaces.iter().map(convert_row).collect::<Result<Vec<_>, _>>()?;

        let mut ids = BTreeSet::new();
        let mut surfaces = BTreeSet::new();
        for row in &rows {
            if !ids.insert(row.id.as_str()) {
                return Err(invalid(row.id.as_str(), "the id is used by another row"));
            }
            if !surfaces.insert(row.surface.as_str()) {
                return Err(invalid(
                    row.id.as_str(),
                    format!("surface `{}` is named by another row", row.surface),
                ));
            }
        }
        for (index, first) in rows.iter().enumerate() {
            for second in &rows[index + 1..] {
                for a in &first.rules {
                    for b in &second.rules {
                        if a.disjoint_on(b).is_none() {
                            return Err(SurfaceCatalogError::Overlap {
                                first: first.id.to_string(),
                                second: second.id.to_string(),
                                detail: format!("{} / {}", a.describe(), b.describe()),
                            });
                        }
                    }
                }
            }
        }
        Ok(Self {
            schema_version: raw.schema_version,
            version: raw.version,
            activity_margin_secs: raw.activity_margin_secs,
            rows,
        })
    }

    /// Every row, in file order.
    pub fn rows(&self) -> &[SurfaceRow] {
        &self.rows
    }

    /// The row with this id.
    pub fn row(&self, id: &str) -> Option<&SurfaceRow> {
        self.rows.iter().find(|row| row.id.as_str() == id)
    }

    /// The surface `key` is on, or `None` when no row describes it. At most
    /// one row can match: the loader refused overlapping rules.
    pub fn identify(&self, key: &SurfaceKey) -> Option<IdentifiedSurface<'_>> {
        self.rows.iter().find_map(|row| {
            row.rules
                .iter()
                .find(|rule| rule.matches(key))
                .map(|rule| IdentifiedSurface { row, rule })
        })
    }
}

#[cfg(test)]
#[path = "surfaces_tests.rs"]
mod tests;

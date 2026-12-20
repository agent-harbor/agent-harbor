// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cold Cache Loss (CCL): which completed turns paid to write a prompt cache
//! that a cache read would have served, and what that cost
//! (`specs/Loss-Metrics.md` § LOSS-AREQ3, milestone LSM4).
//!
//! The module is a pure library over the account cache ledger
//! ([`crate::account_cache`]). Nothing here needs the Prometheus exporter, a
//! clock or the network:
//!
//! - [`classify_turn`] decides one turn from its predecessor in the session.
//! - [`ColdCacheLossTracker`] folds ledger entries, in completion order, into
//!   the three counters the exporter publishes.
//! - [`ColdCacheLossSnapshot`] is the exporter's read-only view of those
//!   counters (`remote::observability::render_cold_cache_loss`).
//!
//! # The rule
//!
//! A served turn is **cold** when all of the following hold:
//!
//! 1. the session has a previous served turn,
//! 2. this turn **continues** that turn (see below: the cacheable prefix the
//!    previous turn left is still the start of this request, so a read was
//!    possible),
//! 3. that turn left something in the cache (it read or wrote tokens),
//! 4. this turn read no cached token, and
//! 5. this turn wrote the cache again.
//!
//! Everything else is not a loss: the first turn of a session, a turn with a
//! new prefix (one that does not continue its predecessor), a turn that read its cache, a turn that wrote nothing, and a
//! turn that answered an error (a refused turn reaches no cache). Condition 3
//! is a narrowing of the spec's text: a prefix that was never cached (below
//! the provider's minimum, or caching off) is first-time creation, not a
//! lost cache, and counting it would invent a loss (LOSS-INV1).
//!
//! # Continuation
//!
//! A conversation's next turn appends the assistant's answer and a new user
//! message to the previous request, so its own `prefix_fingerprint` (the
//! chain entry through the second-to-last block) is a different block's and
//! never equals the previous turn's. Comparing the two would match only a
//! resend of the same history, which real agent traffic hardly ever is.
//!
//! The ledger therefore records the tail of each request's fingerprint chain
//! (`AccountCacheLedgerEntry::prefix_chain_tail`), whose last entry is the
//! fingerprint of the request's own full prefix (the "tip"). Entry `i` of a
//! hash chain depends only on blocks `0..=i`, so a request that extends the
//! previous one contains the previous turn's tip in its chain, and a request
//! whose earlier content was edited diverges at the edit and does not. A turn
//! **continues** its predecessor when either
//!
//! - the predecessor's tip is in this turn's chain: the previous request is
//!   the start of this one, so the cache entry it wrote could be read (a
//!   follow-up); or
//! - the two share `prefix_fingerprint`: the same cacheable prefix with the
//!   last block replaced (a resend).
//!
//! (LOSS-AREQ3, LOSS-T-15.) A request that appends a block where the
//! predecessor's last block was, such as a new file before the question,
//! satisfies neither: the entry the predecessor wrote ends at a block this
//! request does not have. A ledger that predates the tail has no tip, so it
//! classifies by the second form only and never invents a continuation.
//!
//! # The cause
//!
//! - `account_switch`: the ledger says the turn moved to another account
//!   (`account_switched` or `cross_account_cache_cold_reset`). Providers
//!   partition caches by account, so the switch explains the miss whatever
//!   the gap was.
//! - `gap`: the time since the previous turn exceeded the cache lifetime of
//!   the provider and tier ([`CacheLifetimeTable`]). Only a configured
//!   lifetime can give this cause.
//! - `unknown`: anything else, including a lifetime that is not configured,
//!   a gap that does not exceed it (the cache should have been warm, and the
//!   ledger cannot say why it was not), and timestamps that do not parse. The
//!   classifier never guesses (LOSS-INV1).
//!
//! # The loss
//!
//! Counted in **input-token equivalents** (the price of one uncached input
//! token), never in money (LOSS-INV4; money is applied in the dashboard). For
//! a cold turn that wrote `w_t` tokens in tier `t`:
//!
//! ```text
//! loss = sum_t  w_t * (write_ratio_t - read_ratio)
//! ```
//!
//! that is, the prefix cost paid (`w_t * write_ratio_t`) minus the cost a
//! cache read of the same tokens would have been (`w_t * read_ratio`). With
//! the ratios of [`PriceRatios`] (read 0.1, 5-minute write 1.25, 1-hour write
//! 2.0), hand-checked:
//!
//! - 10,000 tokens written to a 5-minute entry: `10000 * 1.25 - 10000 * 0.1`
//!   = 12,500 - 1,000 = 11,500.
//! - 20,000 tokens written to a 1-hour entry: `20000 * 2.0 - 20000 * 0.1`
//!   = 40,000 - 2,000 = 38,000.
//!
//! The ratios are held in thousandths and the counters in thousandths of an
//! input-token equivalent, so the arithmetic is exact integer arithmetic and
//! a counter can never drift down through float rounding.
//!
//! # Series bound
//!
//! LOSS-INV3 allows at most [`MAX_SERIES`] (600) series for cold-cache loss
//! **as a whole**: the three families together, one series per label set in
//! each. A label set is `(agent, account, cause)`, so that is 100 label sets.
//! The tracker names at most [`MAX_NAMED_ACCOUNTS`] (64) `(agent, account)`
//! pairs, in the order each was first declared (the accounts the proxy
//! serves, at every scrape: [`ColdCacheFeed::declare`]) or first paid a
//! cold-turn loss, which is
//! 64 x 3 causes = 192 label sets; every later pair is folded into the one
//! pair `agent="other", account="other"` (3 label sets more, 195 in all, 585
//! series). The fold adds to the same counters, so the totals across series
//! are exactly what they would be unbounded (nothing is dropped), and a
//! named pair keeps its series for the life of the process, so no counter
//! ever disappears or decreases. Admission follows ledger order, so a rebuild
//! from the ledger reproduces the same names. A fleet of 67 accounts therefore
//! shows 64 by name and 3 as `other`.
//!
//! # Rebuild
//!
//! Counters must never decrease, and must survive the ledger being rebuilt
//! (LOSS-T-12). The design is that the **ledger file is the persistent
//! state** and the counters are a deterministic fold of it: the classifier
//! needs only the previous served turn of each session, which a fold carries
//! as it goes, so [`ColdCacheLossTracker::from_entries`] over the persisted
//! JSONL ([`read_ledger_file`]) reproduces every counter exactly. A rebuilt
//! tracker therefore reports at least what the earlier one did (equal when
//! no entry was lost), instead of a second piece of state to keep in step
//! with the ledger. [`ColdCacheLossTracker::observe`] insists on strictly
//! increasing `seq`, so feeding one entry twice cannot double count.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::account_cache::{
    AccountCacheLedger, AccountCacheLedgerEntry, ObservedExchange, parse_ledger_text,
};
use ah_llm_cost::UsageDialect;

// ---------------------------------------------------------------------------
// Price ratios
// ---------------------------------------------------------------------------

/// The price of a cache token relative to an uncached input token, in
/// thousandths (so `1250` is 1.25).
///
/// Source: Anthropic prompt-caching pricing, as recorded in
/// `docs/research/Prompt-Cache-Lifetimes/Anthropic.md` ("Warm vs cold resume
/// cost"): read 0.1x, 5-minute write 1.25x, 1-hour write 2x of the base input
/// price. The spec fixes these three numbers (LOSS-AREQ3); the research notes
/// that newer models read at 0.05x or less, which this table does not model:
/// the model enters only through this table and the spec chose one row for all
/// of them. The default (single-lifetime) write is OpenAI's: 1.0x, "no write
/// charge" (`OpenAI-Azure-xAI-Groq.md`, pricing table). The table lives in the
/// library, never in a label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriceRatios {
    /// A cache read.
    pub read_per_mille: u64,
    /// A write to a 5-minute entry.
    pub write_5m_per_mille: u64,
    /// A write to a 1-hour entry.
    pub write_1h_per_mille: u64,
    /// A write at the provider's single default lifetime.
    pub write_default_per_mille: u64,
}

impl PriceRatios {
    /// The ratios of `specs/Loss-Metrics.md` (LOSS-AREQ3).
    pub const SPEC: Self = Self {
        read_per_mille: 100,
        write_5m_per_mille: 1250,
        write_1h_per_mille: 2000,
        write_default_per_mille: 1000,
    };

    fn write_per_mille(&self, tier: CacheTier) -> u64 {
        match tier {
            CacheTier::Write5m => self.write_5m_per_mille,
            CacheTier::Write1h => self.write_1h_per_mille,
            CacheTier::WriteDefault => self.write_default_per_mille,
        }
    }
}

impl Default for PriceRatios {
    fn default() -> Self {
        Self::SPEC
    }
}

// ---------------------------------------------------------------------------
// Cache lifetimes
// ---------------------------------------------------------------------------

/// The lifetime tier a cache write was made at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CacheTier {
    /// Anthropic's default 5-minute entry.
    Write5m,
    /// Anthropic's `"ttl": "1h"` entry.
    Write1h,
    /// A provider's single lifetime, or a write the ledger cannot tier.
    WriteDefault,
}

/// How long a prompt-cache entry stays usable after the last request, per
/// provider and tier. A pair that is not configured has **no** lifetime, and a
/// loss that depends on it gets `cause="unknown"` (LOSS-INV1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheLifetimeTable {
    entries: BTreeMap<(String, CacheTier), Duration>,
}

impl CacheLifetimeTable {
    /// A table with nothing configured: every cold turn is `unknown`.
    pub fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// This table plus one configured lifetime. `provider` is the name the
    /// price table uses (`UsageDialect::provider`).
    pub fn with(mut self, provider: &str, tier: CacheTier, lifetime: Duration) -> Self {
        self.entries.insert((provider.to_string(), tier), lifetime);
        self
    }

    /// The configured lifetime, or `None`.
    pub fn lifetime(&self, provider: &str, tier: CacheTier) -> Option<Duration> {
        self.entries.get(&(provider.to_string(), tier)).copied()
    }
}

impl Default for CacheLifetimeTable {
    /// The lifetimes the research documents, and nothing else.
    ///
    /// Source: `docs/research/Prompt-Cache-Lifetimes/Anthropic.md` (§1 and
    /// "Implications for a cache-warmth timer"): the 5-minute tier lives 5
    /// minutes and the 1-hour tier 60 minutes, measured from the start of the
    /// request that last wrote or read the entry; the expiry is sliding.
    ///
    /// Deliberately absent, so they resolve to `unknown`:
    ///
    /// - OpenAI and Codex: the dossier gives no per-surface lifetime that a
    ///   (provider, tier) key can hold. It depends on the model generation
    ///   (30 minutes on GPT-5.6 and later; "5 to 10 minutes, up to one hour"
    ///   in memory on older models), which the ledger does not key by, and
    ///   `docs/research/Prompt-Cache-Lifetimes/README.md` lists Codex on a
    ///   ChatGPT plan as measured only to "between 3 and 6 minutes". OpenAI
    ///   also makes no write charge, so a cold OpenAI turn is rare.
    /// - Google and every other provider: implicit-caching surfaces publish no
    ///   lifetime (README, "What has not been measured").
    fn default() -> Self {
        Self::empty()
            .with("anthropic", CacheTier::Write5m, Duration::from_secs(5 * 60))
            .with(
                "anthropic",
                CacheTier::Write1h,
                Duration::from_secs(60 * 60),
            )
    }
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

/// Why a cold turn was cold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColdCause {
    /// The gap since the previous turn exceeded the configured lifetime.
    Gap,
    /// The session moved to another account.
    AccountSwitch,
    /// Neither is established; never a guess.
    Unknown,
}

impl ColdCause {
    /// Every cause, in label order: the closed set a declared account is
    /// exported with at 0 ([`ColdCacheFeed::declare`]).
    pub const ALL: [ColdCause; CAUSES] = [Self::Gap, Self::AccountSwitch, Self::Unknown];

    /// The `cause` label value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gap => "gap",
            Self::AccountSwitch => "account_switch",
            Self::Unknown => "unknown",
        }
    }
}

/// Why a turn is not a loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotLossReason {
    /// The provider answered an error: nothing was written or read.
    NotServed,
    /// The first served turn of the session.
    FirstTurn,
    /// The request does not continue the previous turn's prefix: earlier
    /// content differs, or the previous turn has no fingerprint, so a
    /// continuation is not shown.
    NewPrefix,
    /// The previous turn left nothing in the cache, so nothing was lost.
    NothingWasWarm,
    /// The turn read its cache.
    CacheRead,
    /// The turn wrote nothing, so it paid no prefix.
    NoCacheWrite,
}

/// A cold turn and what it cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColdTurn {
    pub cause: ColdCause,
    /// Tokens the turn wrote to the cache.
    pub write_tokens: u64,
    /// The loss in thousandths of an input-token equivalent.
    pub loss_milli_equivalents: u64,
}

/// The verdict on one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnClass {
    NotLoss(NotLossReason),
    Cold(ColdTurn),
}

/// The `class` label values of `ah_llm_proxy_cold_cache_classified_turns_total`
/// (`specs/Loss-Metrics.md` LOSS-AREQ4), in a fixed order: every completed
/// turn the classifier sees is counted under exactly one of them.
pub const TURN_CLASSES: [&str; 7] = [
    "cold",
    "not_served",
    "first_turn",
    "new_prefix",
    "nothing_was_warm",
    "cache_read",
    "no_cache_write",
];

impl TurnClass {
    /// This verdict's index in [`TURN_CLASSES`].
    pub fn class_index(&self) -> usize {
        match self {
            Self::Cold(_) => 0,
            Self::NotLoss(NotLossReason::NotServed) => 1,
            Self::NotLoss(NotLossReason::FirstTurn) => 2,
            Self::NotLoss(NotLossReason::NewPrefix) => 3,
            Self::NotLoss(NotLossReason::NothingWasWarm) => 4,
            Self::NotLoss(NotLossReason::CacheRead) => 5,
            Self::NotLoss(NotLossReason::NoCacheWrite) => 6,
        }
    }

    /// This verdict's `class` label ([`TURN_CLASSES`]).
    pub fn class_label(&self) -> &'static str {
        TURN_CLASSES[self.class_index()]
    }
}

/// Cache writes of one turn, by tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
struct TierTokens {
    write_5m: u64,
    write_1h: u64,
    write_default: u64,
}

impl TierTokens {
    /// The tier split of an entry. A ledger that predates the split has only
    /// the total; it is taken as an untiered write, never as a guessed tier.
    fn of(entry: &AccountCacheLedgerEntry) -> Self {
        let tiered = entry
            .cache_creation_5m_tokens
            .saturating_add(entry.cache_creation_1h_tokens)
            .saturating_add(entry.cache_creation_default_tokens);
        Self {
            write_5m: entry.cache_creation_5m_tokens,
            write_1h: entry.cache_creation_1h_tokens,
            write_default: entry
                .cache_creation_default_tokens
                .saturating_add(entry.cache_creation_tokens.saturating_sub(tiered)),
        }
    }

    fn total(&self) -> u64 {
        self.write_5m.saturating_add(self.write_1h).saturating_add(self.write_default)
    }

    /// The tiers with a nonzero write.
    fn tiers(&self) -> impl Iterator<Item = CacheTier> + '_ {
        [
            (CacheTier::Write5m, self.write_5m),
            (CacheTier::Write1h, self.write_1h),
            (CacheTier::WriteDefault, self.write_default),
        ]
        .into_iter()
        .filter(|(_, tokens)| *tokens > 0)
        .map(|(tier, _)| tier)
    }

    /// `sum_t tokens_t * (write_ratio_t - read_ratio)`, in thousandths of an
    /// input-token equivalent. A write cheaper than a read cannot make a
    /// negative loss: the term floors at zero.
    fn loss_milli_equivalents(&self, ratios: &PriceRatios) -> u64 {
        [
            (CacheTier::Write5m, self.write_5m),
            (CacheTier::Write1h, self.write_1h),
            (CacheTier::WriteDefault, self.write_default),
        ]
        .into_iter()
        .fold(0u64, |total, (tier, tokens)| {
            let excess = ratios.write_per_mille(tier).saturating_sub(ratios.read_per_mille);
            total.saturating_add(tokens.saturating_mul(excess))
        })
    }
}

/// What the classifier remembers of a session's previous served turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PriorTurn {
    /// When the turn's request started (completion minus latency): the cache
    /// lifetime runs from the start of the request that wrote or read the
    /// entry (`Anthropic.md` §1, "Expiry semantics"). `None` if the ledger's
    /// timestamp does not parse.
    started_at: Option<DateTime<Utc>>,
    prefix_fingerprint: Option<String>,
    /// The fingerprint of the turn's own full prefix: the last entry of its
    /// recorded chain tail (`None` for a ledger written without one).
    tip: Option<String>,
    left_warm: bool,
    writes: TierTokens,
}

impl PriorTurn {
    /// Remember `entry` as a session's previous turn.
    pub fn of(entry: &AccountCacheLedgerEntry) -> Self {
        Self {
            started_at: request_start(entry),
            prefix_fingerprint: entry.prefix_fingerprint.clone(),
            tip: entry.prefix_chain_tail.last().cloned(),
            left_warm: entry.cache_read_tokens > 0 || entry.cache_creation_tokens > 0,
            writes: TierTokens::of(entry),
        }
    }
}

/// Whether `entry` continues the conversation `prior` is the previous turn
/// of. Two forms, see the module documentation, "Continuation": the same
/// cacheable prefix (equal `prefix_fingerprint`, a resend), or the previous
/// request is the start of this one (its tip is in this turn's chain tail, a
/// follow-up). Without a fingerprint on either side nothing shows a shared
/// prefix.
fn continues(prior: &PriorTurn, entry: &AccountCacheLedgerEntry) -> bool {
    let same_prefix = matches!(
        (&prior.prefix_fingerprint, &entry.prefix_fingerprint),
        (Some(before), Some(now)) if before == now
    );
    let extends = prior
        .tip
        .as_deref()
        .is_some_and(|tip| entry.prefix_chain_tail.iter().any(|fingerprint| fingerprint == tip));
    same_prefix || extends
}

fn request_start(entry: &AccountCacheLedgerEntry) -> Option<DateTime<Utc>> {
    let completed = DateTime::parse_from_rfc3339(&entry.recorded_at).ok()?.with_timezone(&Utc);
    let latency = chrono::Duration::milliseconds(i64::try_from(entry.latency_ms).ok()?);
    completed.checked_sub_signed(latency)
}

fn is_served(entry: &AccountCacheLedgerEntry) -> bool {
    (200..300).contains(&entry.status)
}

/// Classify `entry` against the previous served turn of its session.
///
/// Pure: no clock, no I/O, no state. `prior` is `None` for the first served
/// turn of a session. See the module documentation for the rule, the cause and
/// the loss formula.
pub fn classify_turn(
    prior: Option<&PriorTurn>,
    entry: &AccountCacheLedgerEntry,
    lifetimes: &CacheLifetimeTable,
    ratios: &PriceRatios,
) -> TurnClass {
    if !is_served(entry) {
        return TurnClass::NotLoss(NotLossReason::NotServed);
    }
    let Some(prior) = prior else {
        return TurnClass::NotLoss(NotLossReason::FirstTurn);
    };
    if !continues(prior, entry) {
        return TurnClass::NotLoss(NotLossReason::NewPrefix);
    }
    if !prior.left_warm {
        return TurnClass::NotLoss(NotLossReason::NothingWasWarm);
    }
    if entry.cache_read_tokens > 0 {
        return TurnClass::NotLoss(NotLossReason::CacheRead);
    }
    let writes = TierTokens::of(entry);
    if writes.total() == 0 {
        return TurnClass::NotLoss(NotLossReason::NoCacheWrite);
    }
    TurnClass::Cold(ColdTurn {
        cause: cold_cause(prior, entry, &writes, lifetimes),
        write_tokens: writes.total(),
        loss_milli_equivalents: writes.loss_milli_equivalents(ratios),
    })
}

fn cold_cause(
    prior: &PriorTurn,
    entry: &AccountCacheLedgerEntry,
    writes: &TierTokens,
    lifetimes: &CacheLifetimeTable,
) -> ColdCause {
    // The account moved: the provider partitions caches by account, so the
    // switch is the cause however long the gap was.
    if entry.account.account_switched || entry.account.cross_account_cache_cold_reset {
        return ColdCause::AccountSwitch;
    }
    let Some(provider) = UsageDialect::from_path(&entry.path).provider() else {
        return ColdCause::Unknown;
    };
    let (Some(before), Some(now)) = (prior.started_at, request_start(entry)) else {
        return ColdCause::Unknown;
    };
    // A negative gap is a clock fault, not a long wait.
    let Ok(gap) = (now - before).to_std() else {
        return ColdCause::Unknown;
    };
    // Which entry went cold is the one the previous turn left; if it left
    // none of its own (it only read), the tier this turn rewrote at stands in.
    let tiers: Vec<CacheTier> = if prior.writes.total() > 0 {
        prior.writes.tiers().collect()
    } else {
        writes.tiers().collect()
    };
    // This turn read nothing, so every entry the session held was gone: the
    // gap must exceed the LONGEST lifetime among them. If any tier has no
    // configured lifetime we cannot tell, and say so.
    let mut longest = Duration::ZERO;
    for tier in tiers {
        match lifetimes.lifetime(provider, tier) {
            Some(lifetime) => longest = longest.max(lifetime),
            None => return ColdCause::Unknown,
        }
    }
    if gap > longest {
        ColdCause::Gap
    } else {
        // Inside the lifetime and still cold: the ledger cannot explain it.
        ColdCause::Unknown
    }
}

// ---------------------------------------------------------------------------
// Counters
// ---------------------------------------------------------------------------

/// The labels of a series. Only `agent`, `account` and (added by the key)
/// `cause`: never a model, session, prompt or path (LOSS-INV3).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ColdCacheLabels {
    pub agent: String,
    pub account: String,
}

/// Maps a ledger entry to its series labels.
pub type LabelResolver = fn(&AccountCacheLedgerEntry) -> ColdCacheLabels;

/// The default labels: the credential id is the account, and the agent is the
/// session agent the wire dialect implies (`claude`, `codex`, `gemini`; an
/// unrecognised path is `unknown`). The ledger does not record the session
/// agent itself; a deployment that knows it passes its own resolver.
pub fn default_labels(entry: &AccountCacheLedgerEntry) -> ColdCacheLabels {
    let agent = match UsageDialect::from_path(&entry.path) {
        UsageDialect::AnthropicMessages => "claude",
        UsageDialect::OpenAiChatCompletions | UsageDialect::OpenAiResponses => "codex",
        UsageDialect::GeminiGenerateContent => "gemini",
        UsageDialect::Unknown => "unknown",
    };
    ColdCacheLabels {
        agent: agent.to_string(),
        account: entry.credential_id.clone(),
    }
}

/// LOSS-INV3: the most series cold-cache loss may export, all three families
/// together.
pub const MAX_SERIES: usize = 600;

/// The metric families cold-cache loss exports.
const FAMILIES: usize = 3;

/// The values of the `cause` label.
const CAUSES: usize = 3;

/// How many `(agent, account)` pairs are named in the series; later ones are
/// folded into [`OTHER`]. See the module documentation, "Series bound".
pub const MAX_NAMED_ACCOUNTS: usize = 64;

/// The `agent` and `account` label value of the folded pairs.
pub const OTHER: &str = "other";

// The bound is a property of these constants, so the compiler checks it: the
// named pairs plus the one folded pair, each with every cause, in every
// family.
const _: () = assert!((MAX_NAMED_ACCOUNTS + 1) * CAUSES * FAMILIES <= MAX_SERIES);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SeriesTotals {
    turns: u64,
    write_tokens: u64,
    loss_milli_equivalents: u64,
}

/// One exported series (a label set with its three counters).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ColdCacheSeries {
    pub agent: String,
    pub account: String,
    pub cause: ColdCause,
    pub turns: u64,
    pub write_tokens: u64,
    /// Input-token equivalents (thousandths converted to a fraction).
    pub loss_input_token_equivalents: f64,
}

/// A point-in-time copy of the counters, sorted by label set.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ColdCacheLossSnapshot {
    pub series: Vec<ColdCacheSeries>,
    /// How many classified turns fell in each class, in [`TURN_CLASSES`]
    /// order (LOSS-AREQ4).
    pub classified: [u64; TURN_CLASSES.len()],
}

impl ColdCacheLossSnapshot {
    /// Whether no cold turn has been counted: no loss series to export. The
    /// class counts ([`Self::classified`]) do not make a snapshot non-empty.
    pub fn is_empty(&self) -> bool {
        self.series.is_empty()
    }

    /// These counters minus `baseline` (an earlier snapshot of the same
    /// tracker), series by series; a series of `baseline` stays, at what was
    /// added since. Counters only rise, so nothing saturates in practice.
    pub fn since(&self, baseline: &ColdCacheLossSnapshot) -> ColdCacheLossSnapshot {
        // The exported value is a count of thousandths divided by 1000, so
        // rounding recovers the count exactly.
        let milli = |equivalents: f64| (equivalents * 1000.0).round() as u64;
        let before: BTreeMap<(&str, &str, ColdCause), &ColdCacheSeries> = baseline
            .series
            .iter()
            .map(|series| {
                (
                    (series.agent.as_str(), series.account.as_str(), series.cause),
                    series,
                )
            })
            .collect();
        ColdCacheLossSnapshot {
            series: self
                .series
                .iter()
                .map(|series| {
                    let key = (series.agent.as_str(), series.account.as_str(), series.cause);
                    match before.get(&key) {
                        Some(base) => ColdCacheSeries {
                            turns: series.turns.saturating_sub(base.turns),
                            write_tokens: series.write_tokens.saturating_sub(base.write_tokens),
                            // Subtracted in the thousandths the tracker counts in,
                            // so 15.7 - 12.5 renders as 3.2.
                            loss_input_token_equivalents: milli(series.loss_input_token_equivalents)
                                .saturating_sub(milli(base.loss_input_token_equivalents))
                                as f64
                                / 1000.0,
                            ..series.clone()
                        },
                        None => series.clone(),
                    }
                })
                .collect(),
            classified: std::array::from_fn(|index| {
                self.classified[index].saturating_sub(baseline.classified[index])
            }),
        }
    }
}

/// Folds ledger entries into the cold-cache counters.
///
/// Counters only ever add (saturating), so none decreases. Entries must be
/// observed in ledger order; see the module documentation for why that, and
/// the persisted ledger, are what make the counters survive a rebuild.
#[derive(Debug, Clone)]
pub struct ColdCacheLossTracker {
    lifetimes: CacheLifetimeTable,
    ratios: PriceRatios,
    labels: LabelResolver,
    last_seq: Option<u64>,
    prior_by_session: HashMap<String, PriorTurn>,
    /// The pairs named in the series so far (at most [`MAX_NAMED_ACCOUNTS`]).
    named: BTreeSet<ColdCacheLabels>,
    totals: BTreeMap<(ColdCacheLabels, ColdCause), SeriesTotals>,
    /// Classified turns per class, in [`TURN_CLASSES`] order.
    classified: [u64; TURN_CLASSES.len()],
    /// When each session's latest turn completed (Unix ms), for the
    /// retention of [`ColdCacheFeed`] (LOSS-AREQ4).
    last_seen_ms: HashMap<String, i64>,
}

/// The state of a [`ColdCacheLossTracker`] a checkpoint keeps (its counters
/// and what the next turn of each session is classified against). Sorted, so
/// equal trackers give equal states.
///
/// Format rule (checkpoint version 1): a field added later carries
/// `#[serde(default)]`, so a checkpoint an older proxy wrote keeps loading;
/// the class counts are keyed by class name, so a class added later starts at
/// 0 and an unknown one is ignored. Only a change an older checkpoint cannot
/// be read under bumps the version.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct TrackerState {
    last_seq: Option<u64>,
    priors: Vec<(String, PriorTurn)>,
    last_seen_ms: Vec<(String, i64)>,
    named: Vec<ColdCacheLabels>,
    totals: Vec<(ColdCacheLabels, ColdCause, SeriesTotals)>,
    classified: BTreeMap<String, u64>,
}

impl TrackerState {
    /// Drop every session in `sessions`.
    fn without(mut self, sessions: &BTreeSet<String>) -> Self {
        self.priors.retain(|(session, _)| !sessions.contains(session));
        self.last_seen_ms.retain(|(session, _)| !sessions.contains(session));
        self
    }
}

impl ColdCacheLossTracker {
    /// A tracker with the research lifetimes, the spec ratios and the default
    /// labels.
    pub fn new() -> Self {
        Self::with_config(
            CacheLifetimeTable::default(),
            PriceRatios::SPEC,
            default_labels,
        )
    }

    /// A tracker with its own lifetime table, ratios and labelling.
    pub fn with_config(
        lifetimes: CacheLifetimeTable,
        ratios: PriceRatios,
        labels: LabelResolver,
    ) -> Self {
        Self {
            lifetimes,
            ratios,
            labels,
            last_seq: None,
            prior_by_session: HashMap::new(),
            named: BTreeSet::new(),
            totals: BTreeMap::new(),
            classified: [0; TURN_CLASSES.len()],
            last_seen_ms: HashMap::new(),
        }
    }

    /// The labels a loss of `entry` is counted under: its own while the pair is
    /// named or there is room to name it, else the folded pair.
    fn series_labels(&mut self, entry: &AccountCacheLedgerEntry) -> ColdCacheLabels {
        let labels = (self.labels)(entry);
        self.admit(labels)
    }

    /// Declare `pairs` (the accounts the proxy serves) at 0 for every cause
    /// (LOSS-AREQ3, LOSS-AREQ7): each is named while there is room, as a loss
    /// would name it, else folded into the `other` pair, so a declared series
    /// is exported at 0 before its first cold turn and `increase()` sees that
    /// turn. Adds nothing to any counter; the series bound holds as for
    /// losses (at most 64 named pairs and `other`, 585 series).
    pub fn declare(&mut self, pairs: impl IntoIterator<Item = ColdCacheLabels>) {
        for pair in pairs {
            let labels = self.admit(pair);
            for cause in ColdCause::ALL {
                self.totals.entry((labels.clone(), cause)).or_default();
            }
        }
    }

    /// `labels` itself while it is named or there is room to name it, else
    /// the folded pair.
    fn admit(&mut self, labels: ColdCacheLabels) -> ColdCacheLabels {
        if self.named.contains(&labels) {
            return labels;
        }
        if self.named.len() < MAX_NAMED_ACCOUNTS {
            self.named.insert(labels.clone());
            return labels;
        }
        ColdCacheLabels {
            agent: OTHER.to_string(),
            account: OTHER.to_string(),
        }
    }

    /// Fold `entries` (in ledger order) into a fresh tracker.
    pub fn from_entries(
        entries: &[AccountCacheLedgerEntry],
        lifetimes: CacheLifetimeTable,
    ) -> Result<Self> {
        let mut tracker = Self::with_config(lifetimes, PriceRatios::SPEC, default_labels);
        for entry in entries {
            tracker.observe(entry)?;
        }
        Ok(tracker)
    }

    /// Classify one completed turn and add it to the counters if it is cold.
    ///
    /// Errors, and changes nothing, when `entry.seq` does not exceed the last
    /// observed one: an entry fed twice or out of order would double count or
    /// pair a turn with the wrong predecessor.
    pub fn observe(&mut self, entry: &AccountCacheLedgerEntry) -> Result<TurnClass> {
        if self.last_seq.is_some_and(|last| entry.seq <= last) {
            bail!(
                "ledger entry seq {} is not after the last observed seq {:?}",
                entry.seq,
                self.last_seq
            );
        }
        self.last_seq = Some(entry.seq);
        let prior = self.prior_by_session.get(&entry.session_id);
        let class = classify_turn(prior, entry, &self.lifetimes, &self.ratios);
        let counted = &mut self.classified[class.class_index()];
        *counted = counted.saturating_add(1);
        if let TurnClass::Cold(cold) = class {
            let key = (self.series_labels(entry), cold.cause);
            let totals = self.totals.entry(key).or_default();
            totals.turns = totals.turns.saturating_add(1);
            totals.write_tokens = totals.write_tokens.saturating_add(cold.write_tokens);
            totals.loss_milli_equivalents =
                totals.loss_milli_equivalents.saturating_add(cold.loss_milli_equivalents);
        }
        if let Ok(completed) = DateTime::parse_from_rfc3339(&entry.recorded_at) {
            let at = completed.timestamp_millis();
            let seen = self.last_seen_ms.entry(entry.session_id.clone()).or_insert(at);
            *seen = (*seen).max(at);
        }
        // Only a served turn moves the session's reference point; a refused
        // turn left the cache as it was.
        if is_served(entry) {
            self.prior_by_session.insert(entry.session_id.clone(), PriorTurn::of(entry));
        }
        Ok(class)
    }

    /// The tracker's state, for a checkpoint.
    fn state(&self) -> TrackerState {
        let mut priors: Vec<(String, PriorTurn)> = self
            .prior_by_session
            .iter()
            .map(|(session, prior)| (session.clone(), prior.clone()))
            .collect();
        priors.sort_by(|a, b| a.0.cmp(&b.0));
        let mut last_seen_ms: Vec<(String, i64)> =
            self.last_seen_ms.iter().map(|(session, at)| (session.clone(), *at)).collect();
        last_seen_ms.sort();
        TrackerState {
            last_seq: self.last_seq,
            priors,
            last_seen_ms,
            named: self.named.iter().cloned().collect(),
            totals: self
                .totals
                .iter()
                .map(|((labels, cause), totals)| (labels.clone(), *cause, *totals))
                .collect(),
            classified: TURN_CLASSES
                .iter()
                .zip(self.classified)
                .map(|(class, count)| ((*class).to_string(), count))
                .collect(),
        }
    }

    /// A tracker holding `state` (the inverse of [`Self::state`]), with the
    /// spec ratios and the default labels.
    fn from_state(state: TrackerState, lifetimes: CacheLifetimeTable) -> Self {
        Self {
            lifetimes,
            ratios: PriceRatios::SPEC,
            labels: default_labels,
            last_seq: state.last_seq,
            prior_by_session: state.priors.into_iter().collect(),
            named: state.named.into_iter().collect(),
            totals: state
                .totals
                .into_iter()
                .map(|(labels, cause, totals)| ((labels, cause), totals))
                .collect(),
            classified: TURN_CLASSES
                .map(|class| state.classified.get(class).copied().unwrap_or_default()),
            last_seen_ms: state.last_seen_ms.into_iter().collect(),
        }
    }

    /// The sessions whose latest turn completed before `cutoff_ms`. A later
    /// turn of a forgotten session is its `first_turn`, never a loss
    /// (LOSS-INV1); the counters keep everything it was counted under.
    fn sessions_idle_since(&self, cutoff_ms: i64) -> BTreeSet<String> {
        let mut idle: BTreeSet<String> = self
            .last_seen_ms
            .iter()
            .filter(|(_, at)| **at < cutoff_ms)
            .map(|(session, _)| session.clone())
            .collect();
        // A session with no recorded activity (its entries' times did not
        // parse) has nothing to keep it.
        idle.extend(
            self.prior_by_session
                .keys()
                .filter(|session| !self.last_seen_ms.contains_key(*session))
                .cloned(),
        );
        idle
    }

    /// Forget `sessions` (from [`Self::sessions_idle_since`]).
    fn forget_sessions(&mut self, sessions: &BTreeSet<String>) {
        self.last_seen_ms.retain(|session, _| !sessions.contains(session));
        self.prior_by_session.retain(|session, _| !sessions.contains(session));
    }

    /// The counters now, sorted by (agent, account, cause).
    pub fn snapshot(&self) -> ColdCacheLossSnapshot {
        ColdCacheLossSnapshot {
            series: self
                .totals
                .iter()
                .map(|((labels, cause), totals)| ColdCacheSeries {
                    agent: labels.agent.clone(),
                    account: labels.account.clone(),
                    cause: *cause,
                    turns: totals.turns,
                    write_tokens: totals.write_tokens,
                    loss_input_token_equivalents: totals.loss_milli_equivalents as f64 / 1000.0,
                })
                .collect(),
            classified: self.classified,
        }
    }
}

impl Default for ColdCacheLossTracker {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// The offline report (LOSS-AREQ4)
// ---------------------------------------------------------------------------

/// The file, in a proxy's state directory, that holds its account cache
/// ledger (`serve-remote` keeps it in its CA state directory).
pub const COLD_CACHE_LEDGER_FILE: &str = "cold-cache-ledger.jsonl";

/// The older segment a rotation keeps next to [`COLD_CACHE_LEDGER_FILE`]
/// (LOSS-AREQ4): the one before it is deleted by the move.
pub const COLD_CACHE_OLDER_SEGMENT_FILE: &str = "cold-cache-ledger.1.jsonl";

/// The checkpoint of the classifier's state a rotation writes (LOSS-AREQ4).
pub const COLD_CACHE_CHECKPOINT_FILE: &str = "cold-cache-checkpoint.json";

/// The size at which the segment being written is closed (LOSS-AREQ4).
pub const COLD_CACHE_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

/// How many days a session may stay idle before a checkpoint forgets it
/// (LOSS-AREQ4): its next turn is then a `first_turn`.
pub const COLD_CACHE_SESSION_RETENTION_DAYS: i64 = 7;

/// The checkpoint file's content: the classifier's state and the ledger's
/// resume point after the same entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FeedCheckpoint {
    /// The format version (1).
    version: u32,
    tracker: TrackerState,
    ledger: crate::account_cache::ResumePoint,
}

/// An older segment exists only after a rotation, which writes the checkpoint
/// first; one without a checkpoint means the checkpoint was lost, and counting
/// only the current segment would start the counters low without a word
/// (LOSS-INV2).
fn refuse_older_without_checkpoint(
    checkpoint: Option<&FeedCheckpoint>,
    older: &Path,
) -> Result<()> {
    if checkpoint.is_none() && older.exists() {
        bail!(
            "{} exists but the cold-cache checkpoint beside it does not: the counters it carried \
             are lost; move the older segment away to start the counters from the current segment",
            older.display()
        );
    }
    Ok(())
}

/// The checkpoint at `path`, if there is one.
fn read_checkpoint(path: &Path) -> Result<Option<FeedCheckpoint>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let checkpoint: FeedCheckpoint = serde_json::from_slice(&bytes)
                .with_context(|| format!("read the cold-cache checkpoint {}", path.display()))?;
            if checkpoint.version != 1 {
                bail!(
                    "the cold-cache checkpoint {} has format version {}, not 1",
                    path.display(),
                    checkpoint.version
                );
            }
            Ok(Some(checkpoint))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("read the cold-cache checkpoint {}", path.display()))
        }
    }
}

/// How many of a session's most recent served turns the report looks back
/// over for a `new_prefix` turn (the rule the open point of
/// `specs/Loss-Metrics.md` proposes).
pub const REPORT_LOOKBACK_TURNS: usize = 8;

/// The cold turns of one cause in a [`LedgerReport`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct CauseTotals {
    pub turns: u64,
    pub write_tokens: u64,
}

/// Turns per class, keyed by the `class` label ([`TURN_CLASSES`]); every
/// class is present.
pub type ClassCounts = BTreeMap<&'static str, u64>;

fn class_counts(counts: &[u64; TURN_CLASSES.len()]) -> ClassCounts {
    TURN_CLASSES.iter().copied().zip(counts.iter().copied()).collect()
}

/// What [`report_ledger`] found in a ledger.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LedgerReport {
    /// Entries on disk that the diagnosis replayed.
    pub entries: u64,
    /// Distinct AH sessions among them.
    pub sessions: u64,
    /// Turns per class, as the exporter counts them.
    pub classified: ClassCounts,
    /// Cold turns by `cause` label, as the exporter counts them.
    pub cold_by_cause: BTreeMap<&'static str, CauseTotals>,
    /// The last entry the state directory's checkpoint covers, when it has
    /// one ([`report_state_dir`]); the counts above include everything up to
    /// it, the diagnosis below only the entries still on disk.
    pub checkpoint_last_seq: Option<u64>,
    /// `new_prefix` turns whose request extends one of the session's
    /// [`REPORT_LOOKBACK_TURNS`]` - 1` served turns before the immediately
    /// preceding one (that turn's full-prefix fingerprint is in this turn's
    /// chain): the turns an interleaved conversation hides from the rule of
    /// LOSS-AREQ3. A lower bound: the chain keeps the last 32 blocks of a
    /// request, so an earlier turn more than 32 blocks back is not found.
    pub new_prefix_with_an_earlier_match: u64,
    /// Those turns, classified against their most recent match instead of
    /// the immediately preceding turn, as the rule the open point of
    /// `specs/Loss-Metrics.md` proposes would: how many would move to each
    /// class (most would read their cache; the `cold` count is what the loss
    /// counter would gain).
    pub new_prefix_reclassified: ClassCounts,
}

/// Whether `entry`'s request extends the request `prior` was made with: the
/// prior turn's full-prefix fingerprint is in this turn's chain tail (the
/// match the proposed predecessor rule uses; a resend with an equal
/// `prefix_fingerprint` is not counted as one).
fn extends(prior: &PriorTurn, entry: &AccountCacheLedgerEntry) -> bool {
    prior
        .tip
        .as_deref()
        .is_some_and(|tip| entry.prefix_chain_tail.iter().any(|fingerprint| fingerprint == tip))
}

/// Call `on_entry` with every entry of a ledger read from `reader`, line by
/// line, and its line number. Fails, naming the line, on a line that is not an
/// entry, except an unterminated last line (a write that never finished, or
/// one still being written), which ends the read.
fn for_each_entry(
    mut reader: impl std::io::BufRead,
    mut on_entry: impl FnMut(AccountCacheLedgerEntry, u64) -> Result<()>,
) -> Result<()> {
    let mut line = Vec::new();
    let mut number = 0_u64;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).context("read the ledger")? == 0 {
            return Ok(());
        }
        number += 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<AccountCacheLedgerEntry>(&line) {
            Ok(entry) => on_entry(entry, number)?,
            Err(_) if !line.ends_with(b"\n") => return Ok(()),
            Err(error) => bail!("ledger line {number} is not an entry: {error}"),
        }
    }
}

/// The report's diagnosis of the entries on disk: today's rule replayed over
/// them, and what the proposed predecessor rule would make of each
/// `new_prefix` turn.
struct Diagnosis {
    tracker: ColdCacheLossTracker,
    lifetimes: CacheLifetimeTable,
    recent: HashMap<String, std::collections::VecDeque<PriorTurn>>,
    entries: u64,
    with_an_earlier_match: u64,
    reclassified: [u64; TURN_CLASSES.len()],
}

impl Diagnosis {
    fn new(lifetimes: CacheLifetimeTable) -> Self {
        Self {
            tracker: ColdCacheLossTracker::with_config(
                lifetimes.clone(),
                PriceRatios::SPEC,
                default_labels,
            ),
            lifetimes,
            recent: HashMap::new(),
            entries: 0,
            with_an_earlier_match: 0,
            reclassified: [0; TURN_CLASSES.len()],
        }
    }

    /// Take the next entry on disk. An entry at or before the last one taken
    /// (a segment and a ledger a rotation did not finish moving) is skipped.
    fn take(&mut self, entry: &AccountCacheLedgerEntry) -> Result<()> {
        if self.tracker.last_seq.is_some_and(|last| entry.seq <= last) {
            return Ok(());
        }
        self.entries += 1;
        let class = self.tracker.observe(entry)?;
        let earlier = self.recent.entry(entry.session_id.clone()).or_default();
        if class == TurnClass::NotLoss(NotLossReason::NewPrefix) {
            // The most recent earlier match, as the proposed rule picks it;
            // the immediately preceding turn is the one that did not match.
            if let Some(matched) = earlier.iter().rev().skip(1).find(|prior| extends(prior, entry))
            {
                self.with_an_earlier_match += 1;
                let moved =
                    classify_turn(Some(matched), entry, &self.lifetimes, &PriceRatios::SPEC);
                self.reclassified[moved.class_index()] += 1;
            }
        }
        if is_served(entry) {
            earlier.push_back(PriorTurn::of(entry));
            if earlier.len() > REPORT_LOOKBACK_TURNS {
                earlier.pop_front();
            }
        }
        Ok(())
    }
}

/// Cold turns by cause, from a tracker's counters.
fn cold_by_cause(tracker: &ColdCacheLossTracker) -> BTreeMap<&'static str, CauseTotals> {
    let mut by_cause: BTreeMap<&'static str, CauseTotals> = BTreeMap::new();
    for ((_, cause), totals) in &tracker.totals {
        let sum = by_cause.entry(cause.as_str()).or_default();
        sum.turns = sum.turns.saturating_add(totals.turns);
        sum.write_tokens = sum.write_tokens.saturating_add(totals.write_tokens);
    }
    by_cause
}

/// Classify every entry of one ledger read from `reader`, line by line, as the
/// exporter would, and report the classes, the cold turns by cause, and what
/// the proposed predecessor rule would make of the `new_prefix` turns
/// (`specs/Loss-Metrics.md` LOSS-AREQ4). Read only; the ledger is never held in
/// memory whole. Fails, naming the line, on a line that is not an entry or an
/// entry out of order, except an unterminated last line.
pub fn report_ledger(
    reader: impl std::io::BufRead,
    lifetimes: CacheLifetimeTable,
) -> Result<LedgerReport> {
    let mut diagnosis = Diagnosis::new(lifetimes);
    for_each_entry(reader, |entry, number| {
        if diagnosis.tracker.last_seq.is_some_and(|last| entry.seq <= last) {
            bail!(
                "ledger line {number}: seq {} is not after the last one",
                entry.seq
            );
        }
        diagnosis.take(&entry).with_context(|| format!("ledger line {number}"))
    })?;
    Ok(LedgerReport {
        entries: diagnosis.entries,
        sessions: diagnosis.recent.len() as u64,
        classified: class_counts(&diagnosis.tracker.classified),
        cold_by_cause: cold_by_cause(&diagnosis.tracker),
        new_prefix_with_an_earlier_match: diagnosis.with_an_earlier_match,
        new_prefix_reclassified: class_counts(&diagnosis.reclassified),
        checkpoint_last_seq: None,
    })
}

/// The report of a proxy's state directory: the ledger as `serve-remote`
/// keeps it there (a checkpoint, an older segment and the segment being
/// written, [`ColdCacheFeed`]). The class counts and the cold turns by cause
/// are the exporter's (the checkpoint's counters plus the entries after it);
/// the `new_prefix` diagnosis covers the entries still on disk (the older
/// segment and the current one), the only ones the report can replay. Read
/// only: it never writes, locks or creates a file there.
pub fn report_state_dir(dir: &Path, lifetimes: CacheLifetimeTable) -> Result<LedgerReport> {
    // A rotation by the running proxy between reading the checkpoint and the
    // segments would pair an old checkpoint with a new segment; read again
    // when the checkpoint moved meanwhile.
    for _ in 0..3 {
        let (report, read_at) = report_state_dir_once(dir, lifetimes.clone())?;
        let now = read_checkpoint(&dir.join(COLD_CACHE_CHECKPOINT_FILE))?
            .map(|checkpoint| checkpoint.ledger.last_seq);
        if now == read_at {
            return Ok(report);
        }
    }
    bail!(
        "the cold-cache ledger in {} kept rotating while it was read; try again",
        dir.display()
    )
}

/// One read of [`report_state_dir`], with the checkpoint's `last_seq` it read.
fn report_state_dir_once(
    dir: &Path,
    lifetimes: CacheLifetimeTable,
) -> Result<(LedgerReport, Option<u64>)> {
    let ledger = dir.join(COLD_CACHE_LEDGER_FILE);
    let older = dir.join(COLD_CACHE_OLDER_SEGMENT_FILE);
    let checkpoint = read_checkpoint(&dir.join(COLD_CACHE_CHECKPOINT_FILE))?;
    refuse_older_without_checkpoint(checkpoint.as_ref(), &older)?;
    let covered = checkpoint.as_ref().map_or(0, |checkpoint| checkpoint.ledger.last_seq);
    let mut exporter = match &checkpoint {
        Some(checkpoint) => {
            ColdCacheLossTracker::from_state(checkpoint.tracker.clone(), lifetimes.clone())
        }
        None => {
            ColdCacheLossTracker::with_config(lifetimes.clone(), PriceRatios::SPEC, default_labels)
        }
    };
    let mut diagnosis = Diagnosis::new(lifetimes);
    let open = |path: &Path| -> Result<Option<std::io::BufReader<std::fs::File>>> {
        match std::fs::File::open(path) {
            Ok(file) => Ok(Some(std::io::BufReader::new(file))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("open {}", path.display())),
        }
    };
    if let Some(reader) = open(&older)? {
        for_each_entry(reader, |entry, number| {
            diagnosis
                .take(&entry)
                .with_context(|| format!("{} line {number}", older.display()))
        })?;
    }
    match open(&ledger)? {
        Some(reader) => for_each_entry(reader, |entry, number| {
            diagnosis
                .take(&entry)
                .with_context(|| format!("{} line {number}", ledger.display()))?;
            if entry.seq > covered {
                exporter
                    .observe(&entry)
                    .with_context(|| format!("{} line {number}", ledger.display()))?;
            }
            Ok(())
        })?,
        // Between a rotation's move and its new segment there is none; with
        // a checkpoint that is an empty segment.
        None if checkpoint.is_some() => {}
        None => bail!("no cold-cache ledger at {}", ledger.display()),
    }
    let read_at = checkpoint.as_ref().map(|checkpoint| checkpoint.ledger.last_seq);
    Ok((
        LedgerReport {
            entries: diagnosis.entries,
            sessions: diagnosis.recent.len() as u64,
            classified: class_counts(&exporter.classified),
            cold_by_cause: cold_by_cause(&exporter),
            new_prefix_with_an_earlier_match: diagnosis.with_an_earlier_match,
            new_prefix_reclassified: class_counts(&diagnosis.reclassified),
            checkpoint_last_seq: read_at,
        },
        read_at,
    ))
}

/// Read a persisted ledger (`AccountCacheLedger::create`'s JSONL) back.
///
/// Fails, naming the line, on a line that is not an entry: a counter derived
/// from a silently shortened ledger would be wrong in the quiet direction.
/// The one exception is an unterminated last line, a write that never
/// finished ([`crate::account_cache::parse_ledger_text`]).
pub fn read_ledger_file(path: &Path) -> Result<Vec<AccountCacheLedgerEntry>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read account cache ledger {}", path.display()))?;
    parse_ledger_text(&text)
}

// ---------------------------------------------------------------------------
// The live feed
// ---------------------------------------------------------------------------

/// The cold-cache loss of a long-lived process: a persisted account cache
/// ledger and the counters folded from it (milestone LSM4, production wiring;
/// LOSS-AREQ4 for its retention).
///
/// Every completed inference exchange is recorded in the ledger
/// ([`AccountCacheLedger::record`]) and the resulting entry is classified at
/// once, under one lock so the entries reach the tracker in `seq` order. The
/// persistent state is a checkpoint of the classifier and the ledger after
/// some entry ([`COLD_CACHE_CHECKPOINT_FILE`]) plus the entries recorded since
/// ([`COLD_CACHE_LEDGER_FILE`]): [`Self::open`] loads the one and replays the
/// other, so a restart restores the classifier's state and the lifetime
/// counters (LOSS-INV2). It exports them per process ([`Self::snapshot`],
/// LOSS-AREQ7): minus what it restored, so every restored series starts at 0
/// and Prometheus' `increase()`, which ignores a series' first sample, sees
/// each turn counted after the start. When the segment being
/// written passes [`Retention::segment_bytes`], the feed forgets the sessions
/// idle longer than [`Retention::idle_session`], writes a new checkpoint
/// (atomically: a temporary file renamed over the old one), moves the segment
/// to [`COLD_CACHE_OLDER_SEGMENT_FILE`] (replacing the older one) and starts a
/// new one; so the directory holds at most one checkpoint and two segments.
pub struct ColdCacheFeed {
    state: Mutex<FeedState>,
}

/// When a [`ColdCacheFeed`] closes a segment, and how long it remembers an
/// idle session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub segment_bytes: u64,
    pub idle_session: chrono::Duration,
}

impl Default for Retention {
    /// [`COLD_CACHE_SEGMENT_BYTES`] and [`COLD_CACHE_SESSION_RETENTION_DAYS`].
    fn default() -> Self {
        Self {
            segment_bytes: COLD_CACHE_SEGMENT_BYTES,
            idle_session: chrono::Duration::days(COLD_CACHE_SESSION_RETENTION_DAYS),
        }
    }
}

struct FeedState {
    ledger: AccountCacheLedger,
    tracker: ColdCacheLossTracker,
    /// Where a file-backed feed keeps its checkpoint and its older segment;
    /// `None` in memory.
    files: Option<FeedFiles>,
    retention: Retention,
    /// After a failed rotation, the segment length at which to try again (0:
    /// at the bound).
    retry_at_len: u64,
    /// The counters this process restored at open (LOSS-AREQ7): the exported
    /// values are the counters minus these, so every series a restart
    /// restores is exported at 0 from the first scrape and only rises.
    baseline: ColdCacheLossSnapshot,
}

struct FeedFiles {
    checkpoint: std::path::PathBuf,
    older: std::path::PathBuf,
}

impl std::fmt::Debug for ColdCacheFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColdCacheFeed").finish_non_exhaustive()
    }
}

impl Default for ColdCacheFeed {
    /// A feed that keeps nothing across a restart ([`Self::in_memory`]).
    fn default() -> Self {
        Self::in_memory()
    }
}

impl ColdCacheFeed {
    /// A feed with no file: the counters live as long as the process.
    pub fn in_memory() -> Self {
        Self {
            state: Mutex::new(FeedState {
                ledger: AccountCacheLedger::in_memory(),
                tracker: ColdCacheLossTracker::new(),
                files: None,
                retention: Retention::default(),
                retry_at_len: 0,
                baseline: ColdCacheLossSnapshot::default(),
            }),
        }
    }

    /// A feed over the ledger at `path` (created if absent) with the default
    /// [`Retention`]. See [`Self::open_with`].
    pub fn open(path: &Path, lifetimes: CacheLifetimeTable) -> Result<Self> {
        Self::open_with(path, lifetimes, Retention::default())
    }

    /// A feed over the ledger at `path`, created if absent, with its
    /// checkpoint and older segment beside it. The checkpoint, when there is
    /// one, is loaded and the entries recorded after it are folded into the
    /// counters, so they are what a restarted process reports; the ledger is
    /// read line by line, never whole. A ledger written before checkpoints
    /// existed is read once in full, as the first segment, and rotated at once
    /// when it is past the bound. Fails, and changes nothing, if the
    /// checkpoint or the ledger cannot be read.
    pub fn open_with(
        path: &Path,
        lifetimes: CacheLifetimeTable,
        retention: Retention,
    ) -> Result<Self> {
        let files = FeedFiles {
            checkpoint: path.with_file_name(COLD_CACHE_CHECKPOINT_FILE),
            older: path.with_file_name(COLD_CACHE_OLDER_SEGMENT_FILE),
        };
        let checkpoint = read_checkpoint(&files.checkpoint)?;
        refuse_older_without_checkpoint(checkpoint.as_ref(), &files.older)?;
        let (mut tracker, resume) = match checkpoint {
            Some(checkpoint) => (
                ColdCacheLossTracker::from_state(checkpoint.tracker, lifetimes),
                Some(checkpoint.ledger),
            ),
            None => (
                ColdCacheLossTracker::with_config(lifetimes, PriceRatios::SPEC, default_labels),
                None,
            ),
        };
        let ledger = AccountCacheLedger::resume_from(path, resume, |entry| {
            tracker.observe(&entry).map(|_| ())
        })?;
        let baseline = tracker.snapshot();
        let feed = Self {
            state: Mutex::new(FeedState {
                ledger,
                tracker,
                files: Some(files),
                retention,
                retry_at_len: 0,
                baseline,
            }),
        };
        {
            let mut state = feed.lock();
            if let Err(error) = state.rotate_if_due(Utc::now()) {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "cannot open the cold-cache ledger segment"
                );
            }
        }
        Ok(feed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FeedState> {
        // The state is only ever appended to: a panic elsewhere while the
        // lock was held leaves it usable.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record one completed exchange and classify it.
    pub fn record(&self, exchange: ObservedExchange<'_>) -> Result<TurnClass> {
        self.record_at(exchange, chrono::Utc::now())
    }

    /// [`Self::record`] with the completion time given (see
    /// [`AccountCacheLedger::record_at`]). A rotation that fails is logged and
    /// does not fail the record: the segment grows until a later one succeeds.
    pub fn record_at(
        &self,
        exchange: ObservedExchange<'_>,
        completed_at: DateTime<Utc>,
    ) -> Result<TurnClass> {
        let mut state = self.lock();
        let entry = state.ledger.record_at(exchange, completed_at)?;
        let class = state.tracker.observe(&entry)?;
        if let Err(error) = state.rotate_if_due(completed_at) {
            tracing::warn!(
                error = format!("{error:#}"),
                "cannot open the cold-cache ledger segment"
            );
        }
        Ok(class)
    }

    /// The counters now.
    /// The counters as this process exports them (LOSS-AREQ7): what was
    /// counted since it opened the ledger. A series the restart restored is
    /// exported at 0 until its next turn; a series first seen in this process
    /// is born at its first turn (LOSS-AREQ3: absent until then).
    pub fn snapshot(&self) -> ColdCacheLossSnapshot {
        let state = self.lock();
        state.tracker.snapshot().since(&state.baseline)
    }

    /// Declare the accounts the proxy serves at 0 for every cause
    /// ([`ColdCacheLossTracker::declare`]); the status calls it on every
    /// scrape, before [`Self::snapshot`].
    pub fn declare(&self, pairs: impl IntoIterator<Item = ColdCacheLabels>) {
        self.lock().tracker.declare(pairs);
    }

    /// The counters over the whole ledger, the restored ones included: what
    /// the checkpoint and the ledger hold, for reports and tests.
    pub fn lifetime_snapshot(&self) -> ColdCacheLossSnapshot {
        self.lock().tracker.snapshot()
    }
}

impl FeedState {
    /// Close the segment being written when it has passed the bound: forget
    /// the sessions idle since before `now - idle_session`, write the
    /// checkpoint of the state after the last entry, and move the segment to
    /// the older one's place. The checkpoint is written first, so a crash
    /// between the two steps leaves entries the checkpoint covers in the
    /// segment, which the next start skips.
    fn rotate_if_due(&mut self, now: DateTime<Utc>) -> Result<()> {
        let Some(files) = &self.files else {
            return Ok(());
        };
        // A rotation whose new segment could not be opened left none: open
        // it now, before anything else is recorded.
        if !self.ledger.has_file() {
            return self.ledger.rotate(&files.older);
        }
        let length = self.ledger.segment_len()?;
        if length < self.retention.segment_bytes.max(self.retry_at_len) {
            return Ok(());
        }
        let result = self.rotate(now);
        if let Err(error) = &result {
            // Retry once the segment has grown a little more, not on every
            // record: a rotation that keeps failing (a full disk) must not
            // write and sync a checkpoint, and log, on each request.
            let step = (self.retention.segment_bytes / 8).max(1024 * 1024);
            self.retry_at_len = length.saturating_add(step);
            tracing::warn!(
                error = format!("{error:#}"),
                retry_at_bytes = self.retry_at_len,
                "cannot rotate the cold-cache ledger; it keeps growing until a later rotation \
                 succeeds"
            );
        } else {
            self.retry_at_len = 0;
        }
        Ok(())
    }

    /// One rotation: the checkpoint of the state after the last entry, without
    /// the sessions idle since before `now - idle_session`, written first; then
    /// the segment moved to the older one's place; then the idle sessions
    /// forgotten in memory too. Nothing in memory changes unless the
    /// checkpoint is on disk, so a failed rotation leaves memory and disk
    /// agreeing (LOSS-INV2).
    fn rotate(&mut self, now: DateTime<Utc>) -> Result<()> {
        let Some(files) = &self.files else {
            return Ok(());
        };
        let cutoff = (now - self.retention.idle_session).timestamp_millis();
        let idle = self.tracker.sessions_idle_since(cutoff);
        let (mut cache, next_seq) = self.ledger.resume_state();
        cache.warm.retain(|(key, _)| !idle.contains(&key.session_id));
        cache.current.retain(|(session, _, _)| !idle.contains(session));
        let checkpoint = FeedCheckpoint {
            version: 1,
            tracker: self.tracker.state().without(&idle),
            ledger: crate::account_cache::ResumePoint {
                tracker: cache,
                next_seq,
                last_seq: self.tracker.last_seq.unwrap_or(0),
            },
        };
        write_atomically(&files.checkpoint, &serde_json::to_vec(&checkpoint)?)?;
        self.tracker.forget_sessions(&idle);
        self.ledger.retain_sessions(|session| !idle.contains(session));
        self.ledger.rotate(&files.older)?;
        tracing::info!(
            forgotten_sessions = idle.len(),
            last_seq = checkpoint.ledger.last_seq,
            "rotated the cold-cache ledger"
        );
        Ok(())
    }
}

/// Write `bytes` to `path` so that a reader sees the old content or the new,
/// never a part: a temporary file beside it (owner-only), synced, then renamed
/// over it.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let temporary = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("create {}", temporary.display()))?;
    #[cfg(unix)]
    {
        // A temporary file left by an earlier attempt keeps its mode when
        // reopened; the checkpoint names sessions and accounts.
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict {}", temporary.display()))?;
    }
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write {}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .with_context(|| format!("move {} to {}", temporary.display(), path.display()))?;
    // The rename is durable once the directory is synced (the segment's move
    // that follows must not reach the disk before it).
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)
            .and_then(|dir| dir.sync_all())
            .with_context(|| format!("sync {}", dir.display()))?;
    }
    Ok(())
}

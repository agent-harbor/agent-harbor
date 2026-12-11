// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-request [`CacheObservation`] a capture path records, and the
//! delta encoding that keeps its fingerprint chain small.
//!
//! A conversation's requests share almost all of their prefix, so storing each
//! request's whole chain would store the same hashes over and over. The
//! capture process keeps the last few chains it emitted
//! ([`ObservationEncoder`]) and writes each new chain as "the first `shared`
//! entries of request `base_seq`, followed by `appended`". The reader
//! ([`ObservationDecoder`]) reverses it. `stream_id` scopes `seq`, so two
//! capture processes recorded into one file never resolve each other's bases.
//!
//! # Account attribution (RAR1)
//!
//! Providers partition prompt caches by upstream account or organization
//! (`specs/3rd-Party-Agents/Prompt-Caching.md` § "Per-Account Prompt-Cache
//! Isolation"), so "is this prefix warm?" is only answerable per
//! `(session_id, upstream_account_fingerprint)`. [`AccountCacheTracker`] keeps
//! the expected warm-prefix state under exactly that key and produces an
//! [`AccountCacheAttribution`] for every turn: which account served it, which
//! one served the previous turn, whether the session switched accounts, and
//! whether the switch crossed a cache boundary and therefore reset a warm
//! prefix to cold. Two credentials that share a fingerprint (two API keys of
//! one organization) are a switch but NOT a cold reset.
//! [`account_switch_cost_delta`] prices what such a reset costs.

use std::collections::{HashMap, VecDeque};

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::prices::PriceTable;
use crate::prompt::{self, CacheDirectives, CachePoint};
use crate::usage::{UsageBreakdown, UsageDialect};

/// Version of the [`CacheObservation`] JSON. Readers refuse other versions.
pub const OBSERVATION_SCHEMA_VERSION: u32 = 1;

/// How many recent chains the encoder may use as a base. A main conversation
/// interleaved with a handful of sub-agents still finds its own previous turn.
const ENCODER_HISTORY: usize = 16;

/// A fingerprint chain, delta-encoded against an earlier one.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncodedChain {
    /// The request whose chain this one extends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_seq: Option<u64>,
    /// How many leading entries are taken from the base.
    #[serde(default)]
    pub shared: usize,
    /// The entries after the shared prefix.
    #[serde(default)]
    pub appended: Vec<String>,
}

/// Request-side prompt-cache facts for one captured request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheObservation {
    pub schema_version: u32,
    /// Random id of the capture process that numbered `seq`.
    pub stream_id: String,
    /// Per-stream request number, starting at 1.
    pub seq: u64,
    pub dialect: UsageDialect,
    pub model: String,
    /// The cache directives the request carried.
    #[serde(default)]
    pub directives: CacheDirectives,
    /// Number of cacheable blocks in the flattened prompt.
    pub block_count: usize,
    /// Where the request's prefix is cached, and for how long.
    #[serde(default)]
    pub cache_points: Vec<CachePoint>,
    /// The prefix fingerprint chain.
    pub chain: EncodedChain,
    /// Which upstream account served the request, and whether reaching it
    /// crossed a prompt-cache boundary (RAR1). Absent on captures that did
    /// not know the serving account; optional so observations written before
    /// this field existed still parse under the same schema version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountCacheAttribution>,
}

impl CacheObservation {
    /// Parse a stored observation, refusing an unknown schema version.
    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, String> {
        let observation: Self =
            serde_json::from_slice(bytes).map_err(|error| format!("cache observation: {error}"))?;
        if observation.schema_version != OBSERVATION_SCHEMA_VERSION {
            return Err(format!(
                "cache observation schema {} is not supported (expected {OBSERVATION_SCHEMA_VERSION})",
                observation.schema_version
            ));
        }
        Ok(observation)
    }
}

/// Builds observations for one capture process. Not thread-safe by itself;
/// a capture path that serves concurrent connections wraps it in a mutex.
#[derive(Debug)]
pub struct ObservationEncoder {
    stream_id: String,
    next_seq: u64,
    recent: VecDeque<(u64, Vec<String>)>,
}

impl ObservationEncoder {
    /// A new stream. `stream_id` must be unique per capture process; callers
    /// pass a random UUID.
    pub fn new(stream_id: impl Into<String>) -> Self {
        Self {
            stream_id: stream_id.into(),
            next_seq: 1,
            recent: VecDeque::new(),
        }
    }

    /// Observe one request body. Returns `None` when the body is not a JSON
    /// prompt this crate can flatten (no blocks at all).
    pub fn observe(
        &mut self,
        dialect: UsageDialect,
        model: &str,
        request: &Value,
    ) -> Option<CacheObservation> {
        let flat = prompt::flatten_request(dialect, request);
        if flat.blocks.is_empty() {
            return None;
        }
        let chain = prompt::fingerprint_chain(dialect, model, &flat.blocks);
        let cache_points = prompt::cache_points(dialect, &flat);

        let mut best: Option<(u64, usize)> = None;
        for (seq, previous) in &self.recent {
            let shared = previous.iter().zip(&chain).take_while(|(a, b)| a == b).count();
            if shared > 0 && best.is_none_or(|(_, best_shared)| shared > best_shared) {
                best = Some((*seq, shared));
            }
        }
        let encoded = match best {
            Some((base_seq, shared)) => EncodedChain {
                base_seq: Some(base_seq),
                shared,
                appended: chain[shared..].to_vec(),
            },
            None => EncodedChain {
                base_seq: None,
                shared: 0,
                appended: chain.clone(),
            },
        };

        let seq = self.next_seq;
        self.next_seq += 1;
        self.recent.push_back((seq, chain));
        while self.recent.len() > ENCODER_HISTORY {
            self.recent.pop_front();
        }

        Some(CacheObservation {
            schema_version: OBSERVATION_SCHEMA_VERSION,
            stream_id: self.stream_id.clone(),
            seq,
            dialect,
            model: model.to_string(),
            directives: flat.directives,
            block_count: flat.blocks.len(),
            cache_points,
            chain: encoded,
            account: None,
        })
    }
}

/// Reconstructs full chains from a sequence of observations.
#[derive(Debug, Default)]
pub struct ObservationDecoder {
    chains: HashMap<(String, u64), Vec<String>>,
}

impl ObservationDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The full fingerprint chain of `observation`, or an error when its base
    /// was never seen (a truncated recording).
    pub fn decode(&mut self, observation: &CacheObservation) -> Result<Vec<String>, String> {
        let mut chain = match observation.chain.base_seq {
            None => Vec::new(),
            Some(base_seq) => {
                let base = self.chains.get(&(observation.stream_id.clone(), base_seq)).ok_or_else(
                    || format!("base request {base_seq} of this chain was not recorded"),
                )?;
                if base.len() < observation.chain.shared {
                    return Err(format!(
                        "base request {base_seq} has {} entries, {} are claimed shared",
                        base.len(),
                        observation.chain.shared
                    ));
                }
                base[..observation.chain.shared].to_vec()
            }
        };
        chain.extend(observation.chain.appended.iter().cloned());
        if chain.len() != observation.block_count {
            return Err(format!(
                "decoded chain has {} entries for {} blocks",
                chain.len(),
                observation.block_count
            ));
        }
        self.chains.insert(
            (observation.stream_id.clone(), observation.seq),
            chain.clone(),
        );
        Ok(chain)
    }
}

/// The cache-boundary key: one session's prefix as seen by one upstream
/// account or organization.
///
/// `upstream_account_fingerprint` names the provider's cache partition, not
/// the local credential: the organization / workspace ID where the provider
/// exposes one, the account ID (`chatgpt-account-id`, Anthropic account UUID)
/// otherwise, and only as a last resort a hash of the credential itself. Two
/// local credentials with the same fingerprint share a warm cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCacheKey {
    pub session_id: String,
    pub upstream_account_fingerprint: String,
}

/// The account side of one turn's cache telemetry (RAR1, `RAR-AREQ6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCacheAttribution {
    pub session_id: String,
    /// The local credential / account label that served this turn.
    pub account_id: String,
    /// The provider cache partition `account_id` belongs to.
    pub upstream_account_fingerprint: String,
    /// The account that served the session's previous successful turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_account_id: Option<String>,
    /// The previous account's cache partition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_upstream_account_fingerprint: Option<String>,
    /// The serving account differs from the previous turn's.
    pub account_switched: bool,
    /// The switch crossed a cache partition while the previous partition held
    /// a warm prefix for this session and the new one held none: the provider
    /// must re-write the prefix from scratch.
    pub cross_account_cache_cold_reset: bool,
    /// Prefix tokens this session has warm under the SERVING account's
    /// partition before the turn (what the turn can expect to read).
    pub expected_warm_prefix_tokens: u64,
    /// Prefix tokens left warm under the PREVIOUS partition when the session
    /// moved away from it (zero without a partition change).
    pub abandoned_warm_prefix_tokens: u64,
}

/// One turn as the [`AccountCacheTracker`] saw it: the attribution decided
/// before the response, and the tokens the provider then billed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCacheTurn {
    pub attribution: AccountCacheAttribution,
    pub tokens: UsageBreakdown,
    /// `cache_read / prompt`, or `None` when the turn had no input tokens.
    pub cache_hit_ratio: Option<f64>,
}

/// What the tracker remembers about one `(session, partition)` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct WarmPrefix {
    /// Tokens the provider read or wrote on the key's last successful turn:
    /// the prefix that turn left in the cache.
    tokens: u64,
}

/// The account a session last ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionAccount {
    account_id: String,
    upstream_account_fingerprint: String,
}

/// Expected warm-prefix state keyed by `(session_id,
/// upstream_account_fingerprint)`, with the per-session account history
/// needed to tell a switch from a cold reset.
///
/// Expiry is deliberately NOT modelled here: whether a same-account prefix
/// outlived its lifetime is [`crate::CacheClassifier`]'s question (it knows
/// each cache point's TTL). This type answers only the account question —
/// would the serving partition have had the prefix at all?
#[derive(Debug, Default)]
pub struct AccountCacheTracker {
    warm: HashMap<AccountCacheKey, WarmPrefix>,
    current: HashMap<String, SessionAccount>,
}

/// A serializable copy of an [`AccountCacheTracker`], for a process that
/// keeps it across restarts in a checkpoint instead of replaying every turn
/// it ever recorded (the remote proxy's cold-cache ledger,
/// `specs/Loss-Metrics.md` LOSS-AREQ4). Sorted, so equal trackers give equal
/// states.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCacheTrackerState {
    /// `(key, tokens)`: the prefix each `(session, partition)` key left warm.
    pub warm: Vec<(AccountCacheKey, u64)>,
    /// `(session_id, account_id, upstream_account_fingerprint)`: the account
    /// each session last ran on.
    pub current: Vec<(String, String, String)>,
}

impl AccountCacheTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The tracker's state, for a checkpoint.
    pub fn state(&self) -> AccountCacheTrackerState {
        let mut warm: Vec<(AccountCacheKey, u64)> =
            self.warm.iter().map(|(key, warm)| (key.clone(), warm.tokens)).collect();
        warm.sort();
        let mut current: Vec<(String, String, String)> = self
            .current
            .iter()
            .map(|(session, account)| {
                (
                    session.clone(),
                    account.account_id.clone(),
                    account.upstream_account_fingerprint.clone(),
                )
            })
            .collect();
        current.sort();
        AccountCacheTrackerState { warm, current }
    }

    /// A tracker holding `state` (the inverse of [`Self::state`]).
    pub fn from_state(state: AccountCacheTrackerState) -> Self {
        Self {
            warm: state
                .warm
                .into_iter()
                .map(|(key, tokens)| (key, WarmPrefix { tokens }))
                .collect(),
            current: state
                .current
                .into_iter()
                .map(|(session, account_id, upstream_account_fingerprint)| {
                    (
                        session,
                        SessionAccount {
                            account_id,
                            upstream_account_fingerprint,
                        },
                    )
                })
                .collect(),
        }
    }

    /// Forget every session `keep` rejects: its warm prefixes and its account.
    /// A later turn of a forgotten session is attributed as its first.
    pub fn retain_sessions(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.warm.retain(|key, _| keep(&key.session_id));
        self.current.retain(|session, _| keep(session));
    }

    /// The attribution a turn served by `account_id` / `fingerprint` would
    /// get now, without recording it. Used for turns that never reached the
    /// cache (a 403, a 429): they are attributed, but they neither move the
    /// session to the account nor change any warm state.
    pub fn attribute(
        &self,
        session_id: &str,
        account_id: &str,
        upstream_account_fingerprint: &str,
    ) -> AccountCacheAttribution {
        let warm_tokens = |fingerprint: &str| {
            self.warm
                .get(&AccountCacheKey {
                    session_id: session_id.to_string(),
                    upstream_account_fingerprint: fingerprint.to_string(),
                })
                .map_or(0, |warm| warm.tokens)
        };
        let previous = self.current.get(session_id);
        let expected_warm_prefix_tokens = warm_tokens(upstream_account_fingerprint);
        let partition_changed = previous.is_some_and(|previous| {
            previous.upstream_account_fingerprint != upstream_account_fingerprint
        });
        let abandoned_warm_prefix_tokens = match previous {
            Some(previous) if partition_changed => {
                warm_tokens(&previous.upstream_account_fingerprint)
            }
            _ => 0,
        };
        AccountCacheAttribution {
            session_id: session_id.to_string(),
            account_id: account_id.to_string(),
            upstream_account_fingerprint: upstream_account_fingerprint.to_string(),
            previous_account_id: previous.map(|previous| previous.account_id.clone()),
            previous_upstream_account_fingerprint: previous
                .map(|previous| previous.upstream_account_fingerprint.clone()),
            account_switched: previous.is_some_and(|previous| previous.account_id != account_id),
            cross_account_cache_cold_reset: partition_changed
                && abandoned_warm_prefix_tokens > 0
                && expected_warm_prefix_tokens == 0,
            expected_warm_prefix_tokens,
            abandoned_warm_prefix_tokens,
        }
    }

    /// Record a turn the provider served (and billed `tokens` for): attribute
    /// it, then move the session to `account_id` and remember the prefix the
    /// turn left warm under its partition.
    pub fn observe_turn(
        &mut self,
        session_id: &str,
        account_id: &str,
        upstream_account_fingerprint: &str,
        tokens: &UsageBreakdown,
    ) -> AccountCacheTurn {
        let attribution = self.attribute(session_id, account_id, upstream_account_fingerprint);
        let cached_prefix = tokens.cache_read + tokens.cache_write();
        if cached_prefix > 0 {
            self.warm.insert(
                AccountCacheKey {
                    session_id: session_id.to_string(),
                    upstream_account_fingerprint: upstream_account_fingerprint.to_string(),
                },
                WarmPrefix {
                    tokens: cached_prefix,
                },
            );
        }
        self.current.insert(
            session_id.to_string(),
            SessionAccount {
                account_id: account_id.to_string(),
                upstream_account_fingerprint: upstream_account_fingerprint.to_string(),
            },
        );
        AccountCacheTurn {
            attribution,
            tokens: *tokens,
            cache_hit_ratio: tokens.cache_hit_rate(),
        }
    }
}

impl CacheObservation {
    /// Stamp the serving account onto this observation.
    pub fn attribute_account(&mut self, attribution: AccountCacheAttribution) {
        self.account = Some(attribution);
    }
}

/// USD a turn costs MORE when it is served by a switched account
/// (`switched`) than it would have cost on the preserved one (`preserved`):
/// `cost(switched) - cost(preserved)`, priced from `prices` for `model` on
/// `on`. Positive when the switch turned cache reads into cache writes.
/// `None` when either turn's prompt is not priced for `model`.
pub fn account_switch_cost_delta(
    prices: &PriceTable,
    model: &str,
    on: Option<NaiveDate>,
    preserved: &UsageBreakdown,
    switched: &UsageBreakdown,
) -> Option<f64> {
    let (_, preserved_cost) = prices.cost(model, preserved, on)?;
    let (_, switched_cost) = prices.cost(model, switched, on)?;
    Some(switched_cost.total() - preserved_cost.total())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_growing_conversation_is_delta_encoded_and_decodes_exactly() {
        let mut encoder = ObservationEncoder::new("s");
        let mut decoder = ObservationDecoder::new();
        let mut messages = vec![json!({"role": "user", "content": "q0"})];
        let mut previous_len = 0;
        for turn in 0..5 {
            let request = json!({"model": "m", "system": "sys", "messages": messages.clone()});
            let observation = encoder
                .observe(UsageDialect::AnthropicMessages, "m", &request)
                .expect("observation");
            if turn > 0 {
                assert_eq!(observation.chain.shared, previous_len, "turn {turn}");
            }
            let decoded = decoder.decode(&observation).expect("decodes");
            let flat = prompt::flatten_request(UsageDialect::AnthropicMessages, &request);
            assert_eq!(
                decoded,
                prompt::fingerprint_chain(UsageDialect::AnthropicMessages, "m", &flat.blocks)
            );
            previous_len = decoded.len();
            messages.push(json!({"role": "assistant", "content": format!("a{turn}")}));
            messages.push(json!({"role": "user", "content": format!("q{}", turn + 1)}));
        }
    }

    /// RAR1: warm-prefix state is keyed by `(session_id,
    /// upstream_account_fingerprint)`, so an A -> B switch across cache
    /// partitions is a cold reset, while A -> A and a switch between two keys
    /// of one organization are not; the cost of the reset is priced exactly.
    #[test]
    fn test_cross_account_cache_transition_telemetry_and_cold_reset_detection() {
        use crate::prices::PriceTable;
        use crate::usage::normalize_usage;
        use ah_domain_types::TokenUsageSource;

        const MODEL: &str = "claude-sonnet-4-5";
        const PREFIX_TOKENS: u64 = 4200;
        // Every turn is a real Anthropic usage object through the one shared
        // normaliser: input_tokens excludes the cache buckets.
        let anthropic = |read: u64, creation: u64| {
            UsageBreakdown::from_usage(&normalize_usage(
                UsageDialect::AnthropicMessages,
                &json!({"input_tokens": 50, "output_tokens": 100,
                        "cache_read_input_tokens": read,
                        "cache_creation_input_tokens": creation}),
                TokenUsageSource::ProxyResponse,
            ))
        };
        let turn1 = anthropic(0, PREFIX_TOKENS);
        let turn2_on_a = anthropic(PREFIX_TOKENS, 0);
        let turn2_on_b = anthropic(0, PREFIX_TOKENS);
        assert_eq!(turn1.cache_write_5m, PREFIX_TOKENS);
        assert_eq!(turn2_on_a.cache_read, PREFIX_TOKENS);

        // Turn 1 on account A (organization org-a): a cold write, no history.
        let mut preserved = AccountCacheTracker::new();
        let first = preserved.observe_turn("s1", "acct-a", "org-a", &turn1);
        assert_eq!(first.attribution.previous_account_id, None);
        assert!(!first.attribution.account_switched);
        assert!(!first.attribution.cross_account_cache_cold_reset);
        assert_eq!(first.attribution.expected_warm_prefix_tokens, 0);
        assert_eq!(first.cache_hit_ratio, Some(0.0));

        // Turn 2 stays on A: the 4200-token prefix is expected warm and read.
        let mut switched = AccountCacheTracker::new();
        switched.observe_turn("s1", "acct-a", "org-a", &turn1);
        let stay = preserved.observe_turn("s1", "acct-a", "org-a", &turn2_on_a);
        assert_eq!(
            stay.attribution.previous_account_id.as_deref(),
            Some("acct-a")
        );
        assert!(!stay.attribution.account_switched);
        assert!(!stay.attribution.cross_account_cache_cold_reset);
        assert_eq!(stay.attribution.expected_warm_prefix_tokens, PREFIX_TOKENS);
        assert_eq!(stay.attribution.abandoned_warm_prefix_tokens, 0);
        let hit_ratio = stay.cache_hit_ratio.expect("turn 2 has input");
        assert!((hit_ratio - 4200.0 / 4250.0).abs() < 1e-12, "{hit_ratio}");

        // Turn 2 moves to account B (organization org-b): a different cache
        // partition with nothing warm, while A's partition holds 4200 tokens.
        let moved = switched.observe_turn("s1", "acct-b", "org-b", &turn2_on_b);
        let attribution = &moved.attribution;
        assert_eq!(attribution.account_id, "acct-b");
        assert_eq!(attribution.upstream_account_fingerprint, "org-b");
        assert_eq!(attribution.previous_account_id.as_deref(), Some("acct-a"));
        assert_eq!(
            attribution.previous_upstream_account_fingerprint.as_deref(),
            Some("org-a")
        );
        assert!(attribution.account_switched);
        assert!(attribution.cross_account_cache_cold_reset);
        assert_eq!(attribution.expected_warm_prefix_tokens, 0);
        assert_eq!(attribution.abandoned_warm_prefix_tokens, PREFIX_TOKENS);
        assert_eq!(moved.tokens.cache_read, 0);
        assert_eq!(moved.tokens.cache_write(), PREFIX_TOKENS);
        assert_eq!(moved.cache_hit_ratio, Some(0.0));

        // The attribution survives on the request-side observation.
        let mut encoder = ObservationEncoder::new("s");
        let mut observation = encoder
            .observe(
                UsageDialect::AnthropicMessages,
                MODEL,
                &json!({"messages": [{"role": "user", "content": "q"}]}),
            )
            .expect("observation");
        observation.attribute_account(attribution.clone());
        let parsed = CacheObservation::from_json_slice(
            &serde_json::to_vec(&observation).expect("serialize"),
        )
        .expect("parse");
        assert_eq!(parsed.account.as_ref(), Some(attribution));
        assert!(
            serde_json::to_string(&parsed)
                .expect("json")
                .contains("crossAccountCacheColdReset")
        );

        // Cost of the switch, sonnet-4-5 ($3/M input; 5m write 1.25x = $3.75,
        // read 0.1x = $0.30): the 4200 prefix tokens move from read to write.
        // preserved: 50*3 + 4200*0.30 + 100*15 = $0.002910
        // switched:  50*3 + 4200*3.75 + 100*15 = $0.017400
        let prices = PriceTable::builtin().expect("price table");
        let delta = account_switch_cost_delta(&prices, MODEL, None, &turn2_on_a, &turn2_on_b)
            .expect("priced");
        assert!(delta > 0.0);
        assert!((delta - 0.014_49).abs() < 1e-12, "cost delta {delta}");
        assert!(
            account_switch_cost_delta(&prices, MODEL, None, &turn2_on_a, &turn2_on_a)
                .expect("priced")
                .abs()
                < 1e-15
        );

        // Negative control: two keys that share organization org-a are a
        // switch between local accounts but one cache partition, so the
        // prefix stays warm and nothing resets.
        let mut same_org = AccountCacheTracker::new();
        same_org.observe_turn("s1", "acct-a", "org-a", &turn1);
        let sibling = same_org.observe_turn("s1", "acct-a-key-2", "org-a", &turn2_on_a);
        assert!(sibling.attribution.account_switched);
        assert!(!sibling.attribution.cross_account_cache_cold_reset);
        assert_eq!(
            sibling.attribution.expected_warm_prefix_tokens,
            PREFIX_TOKENS
        );
        assert_eq!(sibling.attribution.abandoned_warm_prefix_tokens, 0);

        // Partitions are per session: a second session on B is not a switch,
        // and session s1 returning to A finds A's prefix still warm.
        let other = switched.attribute("s2", "acct-b", "org-b");
        assert_eq!(other.previous_account_id, None);
        assert!(!other.cross_account_cache_cold_reset);
        let back = switched.attribute("s1", "acct-a", "org-a");
        assert!(back.account_switched);
        assert!(!back.cross_account_cache_cold_reset);
        assert_eq!(back.expected_warm_prefix_tokens, PREFIX_TOKENS);
    }

    #[test]
    fn a_missing_base_is_an_error_not_a_wrong_chain() {
        let mut encoder = ObservationEncoder::new("s");
        let request = json!({"messages": [{"role": "user", "content": "x"}]});
        let _first = encoder.observe(UsageDialect::AnthropicMessages, "m", &request);
        let second = encoder.observe(UsageDialect::AnthropicMessages, "m", &request).expect("obs");
        let mut decoder = ObservationDecoder::new();
        assert!(decoder.decode(&second).is_err());
    }

    /// Request numbers start at 1 and grow by one per request of the stream
    /// (`CacheObservation::seq`), and a turn that extends an OLDER request (a
    /// main conversation interleaved with a sub-agent) is encoded against
    /// that request and decodes to its own chain.
    #[test]
    fn interleaved_requests_are_numbered_and_decode_against_their_own_base() {
        let mut encoder = ObservationEncoder::new("s");
        let mut decoder = ObservationDecoder::new();
        let main_1 = json!({"system": "main", "messages": [{"role": "user", "content": "q0"}]});
        let side =
            json!({"system": "sub-agent", "messages": [{"role": "user", "content": "look"}]});
        let main_2 = json!({"system": "main", "messages": [
            {"role": "user", "content": "q0"},
            {"role": "assistant", "content": "a0"},
            {"role": "user", "content": "q1"}
        ]});
        let mut seqs = Vec::new();
        for request in [&main_1, &side, &main_2] {
            let observation = encoder
                .observe(UsageDialect::AnthropicMessages, "m", request)
                .expect("observation");
            seqs.push(observation.seq);
            let flat = prompt::flatten_request(UsageDialect::AnthropicMessages, request);
            assert_eq!(
                decoder.decode(&observation).expect("decodes"),
                prompt::fingerprint_chain(UsageDialect::AnthropicMessages, "m", &flat.blocks),
                "request {}",
                observation.seq
            );
        }
        assert_eq!(seqs, [1, 2, 3]);
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hit / partial / miss classification, per-prefix cache state and predicted
//! expiry.
//!
//! The [`CacheClassifier`] replays one session's requests in order. For each
//! it first PREDICTS, from the prefixes earlier requests wrote and when, what
//! the provider should do; then it reads what the provider DID from the
//! request's usage; then it updates its per-prefix state. A miss is explained
//! by the prediction:
//!
//! | reason | meaning |
//! |---|---|
//! | `cold_start` | no earlier request wrote anything this request could reuse |
//! | `prefix_changed` | earlier requests exist, but this prefix diverges before any of their cache points (`divergedAtBlock`) |
//! | `expired` | the matching prefix was written, but its lifetime ran out (`idleSecs` > `lifetimeSecs`) |
//! | `lookback_overflow` | a live matching prefix exists, but more than [`ANTHROPIC_LOOKBACK_BLOCKS`] blocks before the breakpoint, so Anthropic's lookup never reaches it |
//! | `unexplained` | a hit was predicted and the provider billed a miss |
//!
//! Facts behind the rules are in `specs/3rd-Party-Agents/Prompt-Caching.md`:
//! Anthropic refreshes an entry's lifetime on every hit and looks back about
//! 20 blocks from each breakpoint; OpenAI keeps a prefix for its lifetime
//! after the last write or reuse.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::observation::{CacheObservation, ObservationDecoder};
use crate::usage::{UsageBreakdown, UsageDialect};

/// How far back from a breakpoint Anthropic checks earlier block boundaries
/// for a previous cache entry (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>).
pub const ANTHROPIC_LOOKBACK_BLOCKS: usize = 20;

/// Minimum prompt below which implicit caching never writes: OpenAI 1,024
/// tokens; Gemini 2,048 on the smallest documented model.
fn implicit_minimum_tokens(dialect: UsageDialect) -> u64 {
    match dialect {
        UsageDialect::GeminiGenerateContent => 2048,
        _ => 1024,
    }
}

/// What the provider did, read from usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheOutcome {
    /// Read from the cache, wrote nothing.
    Hit,
    /// Read part from the cache and wrote the rest.
    Partial,
    /// A cache-eligible request that read nothing.
    Miss,
    /// The request asked for no caching and none happened.
    Uncached,
}

/// Why a request missed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum MissReason {
    ColdStart,
    #[serde(rename_all = "camelCase")]
    PrefixChanged {
        diverged_at_block: usize,
    },
    #[serde(rename_all = "camelCase")]
    Expired {
        idle_secs: i64,
        lifetime_secs: u64,
    },
    #[serde(rename_all = "camelCase")]
    LookbackOverflow {
        distance_blocks: usize,
    },
    Unexplained,
    /// The request carried no cache observation (a legacy recording or a
    /// capture path that did not see the request body).
    Unknown,
}

/// The classification of one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCacheClass {
    pub outcome: CacheOutcome,
    /// Set for `miss` outcomes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miss_reason: Option<MissReason>,
    /// Whether the classifier predicted a hit before reading usage.
    pub predicted_hit: bool,
    /// The last block of the prefix predicted to be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predicted_block: Option<usize>,
    /// A miss that a different schedule or layout would have turned into a
    /// hit: every miss except a cold start (and an unknown one).
    pub should_have_been_hit: bool,
}

/// What the classifier knows about one cached prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefixState {
    pub fingerprint: String,
    pub block_index: usize,
    pub last_write: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read: Option<DateTime<Utc>>,
    pub lifetime_secs: u64,
    /// When the provider will drop the prefix unless it is read again.
    pub predicted_expiry: DateTime<Utc>,
}

impl PrefixState {
    fn last_use(&self) -> DateTime<Utc> {
        self.last_read.map_or(self.last_write, |read| read.max(self.last_write))
    }

    fn expiry(&self) -> DateTime<Utc> {
        self.last_use()
            + Duration::seconds(i64::try_from(self.lifetime_secs).unwrap_or(i64::MAX / 2))
    }

    fn alive_at(&self, now: DateTime<Utc>) -> bool {
        now <= self.expiry()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Prediction {
    Hit { block: usize },
    Miss(MissReason),
}

/// Replays one session's requests and classifies each.
#[derive(Debug, Default)]
pub struct CacheClassifier {
    decoder: ObservationDecoder,
    prefixes: HashMap<String, PrefixState>,
    last_chain: Option<Vec<String>>,
}

impl CacheClassifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every prefix the session is known to have cached.
    pub fn prefix_states(&self) -> Vec<PrefixState> {
        let mut states: Vec<PrefixState> = self
            .prefixes
            .values()
            .cloned()
            .map(|mut state| {
                state.predicted_expiry = state.expiry();
                state
            })
            .collect();
        states.sort_by(|a, b| {
            a.last_write.cmp(&b.last_write).then(a.block_index.cmp(&b.block_index))
        });
        states
    }

    /// When the prefix identified by `fingerprint` is predicted to expire.
    ///
    /// The question a persistent agent asks before resuming: if the answer
    /// is in the past, a rebuild costs the same full write as a resume.
    pub fn predicted_expiry(&self, fingerprint: &str) -> Option<DateTime<Utc>> {
        self.prefixes.get(fingerprint).map(PrefixState::expiry)
    }

    fn predict(
        &self,
        chain: &[String],
        observation: &CacheObservation,
        now: DateTime<Utc>,
    ) -> Prediction {
        let mut best_hit: Option<usize> = None;
        let mut overflow: Option<usize> = None;
        let mut expired: Option<(i64, u64)> = None;
        // Longest prefix first, so an explanation names the prefix the request
        // most wanted to reuse.
        for point in observation.cache_points.iter().rev() {
            if point.block_index >= chain.len() {
                continue;
            }
            let top = point.block_index;
            let window_low = if point.explicit {
                top.saturating_sub(ANTHROPIC_LOOKBACK_BLOCKS)
            } else {
                0
            };
            for k in (0..=top).rev() {
                let Some(state) = self.prefixes.get(&chain[k]) else {
                    continue;
                };
                if state.alive_at(now) {
                    if k >= window_low {
                        best_hit = Some(best_hit.map_or(k, |best| best.max(k)));
                    } else if overflow.is_none() {
                        overflow = Some(top - k);
                    }
                    break;
                }
                if expired.is_none() {
                    expired = Some(((now - state.last_use()).num_seconds(), state.lifetime_secs));
                }
            }
        }
        if let Some(block) = best_hit {
            return Prediction::Hit { block };
        }
        if let Some(distance_blocks) = overflow {
            return Prediction::Miss(MissReason::LookbackOverflow { distance_blocks });
        }
        if let Some((idle_secs, lifetime_secs)) = expired {
            return Prediction::Miss(MissReason::Expired {
                idle_secs,
                lifetime_secs,
            });
        }
        match &self.last_chain {
            Some(previous) => Prediction::Miss(MissReason::PrefixChanged {
                diverged_at_block: previous.iter().zip(chain).take_while(|(a, b)| a == b).count(),
            }),
            None => Prediction::Miss(MissReason::ColdStart),
        }
    }

    /// Classify one request made at `at`, given its observation (if the
    /// capture recorded one) and its tokens.
    pub fn observe(
        &mut self,
        at: DateTime<Utc>,
        observation: Option<&CacheObservation>,
        tokens: &UsageBreakdown,
    ) -> RequestCacheClass {
        let read = tokens.cache_read;
        let write = tokens.cache_write();
        let chain = observation.and_then(|observation| self.decoder.decode(observation).ok());

        let (Some(observation), Some(chain)) = (observation, chain) else {
            let outcome = outcome_from_usage(read, write, read > 0 || write > 0);
            return RequestCacheClass {
                outcome,
                miss_reason: (outcome == CacheOutcome::Miss).then_some(MissReason::Unknown),
                predicted_hit: false,
                predicted_block: None,
                should_have_been_hit: false,
            };
        };

        let prediction = self.predict(&chain, observation, at);
        let eligible = !observation.cache_points.is_empty();
        let outcome = outcome_from_usage(read, write, eligible);
        let (predicted_hit, predicted_block) = match &prediction {
            Prediction::Hit { block } => (true, Some(*block)),
            Prediction::Miss(_) => (false, None),
        };
        let miss_reason = (outcome == CacheOutcome::Miss).then(|| match &prediction {
            Prediction::Hit { .. } => MissReason::Unexplained,
            Prediction::Miss(reason) => reason.clone(),
        });
        let should_have_been_hit = matches!(
            miss_reason,
            Some(
                MissReason::PrefixChanged { .. }
                    | MissReason::Expired { .. }
                    | MissReason::LookbackOverflow { .. }
                    | MissReason::Unexplained
            )
        );

        // A read refreshes the entry it read (Anthropic: "refreshed at no
        // cost on each hit"; OpenAI: lifetime counts from the last reuse).
        if read > 0 {
            if let Some(state) =
                predicted_block.and_then(|block| self.prefixes.get_mut(&chain[block]))
            {
                state.last_read = Some(at);
            }
        }
        // Writes create (or re-create) an entry at every cache point. An
        // implicit cache writes without saying so; it is assumed to have
        // written when the prompt was long enough to be cacheable at all.
        let implicit_wrote = observation.cache_points.iter().any(|p| !p.explicit)
            && tokens.prompt() >= implicit_minimum_tokens(observation.dialect);
        if write > 0 || implicit_wrote {
            for point in &observation.cache_points {
                let Some(fingerprint) = chain.get(point.block_index) else {
                    continue;
                };
                let entry =
                    self.prefixes.entry(fingerprint.clone()).or_insert_with(|| PrefixState {
                        fingerprint: fingerprint.clone(),
                        block_index: point.block_index,
                        last_write: at,
                        last_read: None,
                        lifetime_secs: point.lifetime_secs,
                        predicted_expiry: at,
                    });
                // A point that was just READ is refreshed above, not rewritten.
                if Some(point.block_index) != predicted_block || read == 0 {
                    entry.last_write = at;
                    entry.lifetime_secs = point.lifetime_secs;
                }
                entry.predicted_expiry = entry.expiry();
            }
        }
        self.last_chain = Some(chain);

        RequestCacheClass {
            outcome,
            miss_reason,
            predicted_hit,
            predicted_block,
            should_have_been_hit,
        }
    }
}

fn outcome_from_usage(read: u64, write: u64, eligible: bool) -> CacheOutcome {
    match (read > 0, write > 0) {
        (true, false) => CacheOutcome::Hit,
        (true, true) => CacheOutcome::Partial,
        (false, _) if eligible => CacheOutcome::Miss,
        (false, _) => CacheOutcome::Uncached,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observation::ObservationEncoder;
    use serde_json::json;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("time")
    }

    fn tokens(read: u64, write: u64) -> UsageBreakdown {
        UsageBreakdown {
            uncached_input: 10,
            cache_read: read,
            cache_write_5m: write,
            ..UsageBreakdown::default()
        }
    }

    fn request(system: &str, extra_blocks: usize) -> serde_json::Value {
        let mut content = vec![json!({"type": "text", "text": "first"})];
        for index in 0..extra_blocks {
            content.push(json!({"type": "text", "text": format!("block {index}")}));
        }
        if let Some(last) = content.last_mut() {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
        json!({"system": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}],
               "messages": [{"role": "user", "content": content}]})
    }

    #[test]
    fn a_repeat_within_the_lifetime_is_a_predicted_hit_and_refreshes() {
        let mut encoder = ObservationEncoder::new("s");
        let mut classifier = CacheClassifier::new();
        let first = encoder
            .observe(UsageDialect::AnthropicMessages, "m", &request("A", 0))
            .expect("o");
        let class = classifier.observe(at(0), Some(&first), &tokens(0, 500));
        assert_eq!(class.outcome, CacheOutcome::Miss);
        assert_eq!(class.miss_reason, Some(MissReason::ColdStart));
        assert!(!class.should_have_been_hit);

        let second = encoder
            .observe(UsageDialect::AnthropicMessages, "m", &request("A", 0))
            .expect("o");
        let class = classifier.observe(at(240), Some(&second), &tokens(500, 0));
        assert_eq!(class.outcome, CacheOutcome::Hit);
        assert!(class.predicted_hit);

        // Refreshed at t=240, so still alive at t=500 (> 300 after the write).
        let third = encoder
            .observe(UsageDialect::AnthropicMessages, "m", &request("A", 0))
            .expect("o");
        let class = classifier.observe(at(500), Some(&third), &tokens(500, 0));
        assert!(class.predicted_hit, "{class:?}");
        let state = classifier
            .prefix_states()
            .into_iter()
            .max_by_key(|s| s.block_index)
            .expect("state");
        assert_eq!(state.predicted_expiry, at(800));
    }

    #[test]
    fn a_predicted_hit_billed_as_a_miss_is_unexplained() {
        let mut encoder = ObservationEncoder::new("s");
        let mut classifier = CacheClassifier::new();
        let first = encoder
            .observe(UsageDialect::AnthropicMessages, "m", &request("A", 0))
            .expect("o");
        classifier.observe(at(0), Some(&first), &tokens(0, 500));
        let second = encoder
            .observe(UsageDialect::AnthropicMessages, "m", &request("A", 0))
            .expect("o");
        let class = classifier.observe(at(10), Some(&second), &tokens(0, 500));
        assert_eq!(class.miss_reason, Some(MissReason::Unexplained));
        assert!(class.should_have_been_hit);
    }

    #[test]
    fn without_an_observation_the_reason_is_unknown() {
        let mut classifier = CacheClassifier::new();
        let class = classifier.observe(at(0), None, &tokens(0, 100));
        assert_eq!(class.outcome, CacheOutcome::Miss);
        assert_eq!(class.miss_reason, Some(MissReason::Unknown));
        let class = classifier.observe(at(0), None, &tokens(0, 0));
        assert_eq!(class.outcome, CacheOutcome::Uncached);
    }
}

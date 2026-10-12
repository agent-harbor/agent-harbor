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

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::prompt::{self, CacheDirectives, CachePoint};
use crate::usage::UsageDialect;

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

    #[test]
    fn a_missing_base_is_an_error_not_a_wrong_chain() {
        let mut encoder = ObservationEncoder::new("s");
        let request = json!({"messages": [{"role": "user", "content": "x"}]});
        let _first = encoder.observe(UsageDialect::AnthropicMessages, "m", &request);
        let second = encoder.observe(UsageDialect::AnthropicMessages, "m", &request).expect("obs");
        let mut decoder = ObservationDecoder::new();
        assert!(decoder.decode(&second).is_err());
    }
}

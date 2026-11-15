// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The offline tokenizers of the context breakdown
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4, "Counting" and "Tokenizer
//! sources").
//!
//! Counting never calls a provider endpoint and never fetches tokenizer data:
//! OpenAI's encodings are embedded in the `tiktoken-rs` crate, the legacy
//! Claude BPE vocabulary is vendored in `ah-llm-cost`'s data directory and
//! compiled in, and every other family is counted by the scaled estimate
//! (characters divided by 4). `crates/ah-llm-cost/data/tokenizers/THIRD-PARTY.md`
//! records each source, version and licence.
//!
//! | Family | Counter | Answer |
//! | --- | --- | --- |
//! | OpenAI with a tiktoken encoding | `o200k_base` / `cl100k_base` as tiktoken's model table names | exact |
//! | OpenAI newer than the pinned table | scaled estimate | `unsupported_model` |
//! | Claude | legacy Claude BPE | `claude-legacy-bpe`, `proportional` |
//! | Gemini | scaled estimate, by operator decision (no Gemma tokenizer is bundled) | `no_tokenizer` |
//! | any other | scaled estimate | `no_tokenizer` |

use std::sync::OnceLock;

use rustc_hash::FxHashMap;

use ah_llm_cost::context_breakdown::{CharsOverFour, CountingMethod, CountingReason, TokenCounter};
use tiktoken_rs::tokenizer::{Tokenizer, get_tokenizer};
use tiktoken_rs::{CoreBPE, Rank};
use unicode_normalization::UnicodeNormalization;

/// The model family of a request, by its model id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// OpenAI (GPT, o-series, Codex models).
    OpenAi,
    /// Anthropic Claude.
    Claude,
    /// Google Gemini.
    Gemini,
    /// Anything else.
    Other,
}

/// The family of `model`.
pub fn family_of(model: &str) -> Family {
    let lower = model.trim().to_ascii_lowercase();
    // Provider-prefixed ids (`anthropic.claude-...`, `us.anthropic.claude-...`,
    // `models/gemini-...`) name their family inside.
    if lower.contains("claude") {
        return Family::Claude;
    }
    if lower.contains("gemini") {
        return Family::Gemini;
    }
    // `openai/gpt-5`, `azure/gpt-4o`: the model is the last path segment.
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let openai_prefixes = [
        "gpt-",
        "gpt4",
        "chatgpt",
        "codex",
        "ft:gpt",
        "text-embedding",
        "text-davinci",
        "davinci",
        "o1",
        "o3",
        "o4",
        "o5",
    ];
    if get_tokenizer(bare).is_some()
        || openai_prefixes.iter().any(|prefix| bare.starts_with(prefix))
    {
        return Family::OpenAi;
    }
    Family::Other
}

/// The tiktoken encoding of an OpenAI model, as tiktoken's model table names
/// it (`None` for a model newer than the pinned crate, or any other family).
fn tiktoken_encoding(model: &str) -> Option<Tokenizer> {
    get_tokenizer(model.rsplit('/').next().unwrap_or(model))
}

/// Counts with a tiktoken encoding.
struct Tiktoken(&'static CoreBPE);

impl TokenCounter for Tiktoken {
    fn count(&self, text: &str) -> u64 {
        // Special-token text in the prompt is ordinary text to count, as the
        // provider tokenizes the prompt's own text (framing tokens ignored).
        self.0.encode_ordinary(text).len() as u64
    }
}

/// Counts with the legacy Claude BPE (`@anthropic-ai/tokenizer`): the text is
/// NFKC-normalised and encoded with every special token allowed, as that
/// package's `countTokens` does.
pub struct ClaudeLegacyBpe {
    bpe: CoreBPE,
}

impl TokenCounter for ClaudeLegacyBpe {
    fn count(&self, text: &str) -> u64 {
        let normalized: String = text.nfkc().collect();
        self.bpe.encode_with_special_tokens(&normalized).len() as u64
    }
}

/// Why the Claude vocabulary could not be read.
#[derive(Debug, thiserror::Error)]
pub enum VocabularyError {
    /// The JSON is not the vocabulary's shape.
    #[error("the Claude vocabulary is malformed: {0}")]
    Malformed(String),
}

impl ClaudeLegacyBpe {
    /// Read the vocabulary: `claude.json` of `@anthropic-ai/tokenizer`, whose
    /// `bpe_ranks` is `! <first rank>` followed by one base64 token per rank
    /// (tiktoken's text format on one line), with `special_tokens` and the
    /// pre-tokenization pattern `pat_str`.
    pub fn from_json(json: &[u8]) -> Result<Self, VocabularyError> {
        #[derive(serde::Deserialize)]
        struct Vocabulary {
            bpe_ranks: String,
            special_tokens: FxHashMap<String, Rank>,
            pat_str: String,
        }
        let vocabulary: Vocabulary = serde_json::from_slice(json)
            .map_err(|error| VocabularyError::Malformed(error.to_string()))?;
        let mut words = vocabulary.bpe_ranks.split_ascii_whitespace();
        if words.next() != Some("!") {
            return Err(VocabularyError::Malformed(
                "bpe_ranks does not start with `!`".into(),
            ));
        }
        let first: Rank = words
            .next()
            .and_then(|word| word.parse().ok())
            .ok_or_else(|| VocabularyError::Malformed("bpe_ranks has no first rank".into()))?;
        let mut encoder: FxHashMap<Vec<u8>, Rank> = FxHashMap::default();
        for (offset, word) in words.enumerate() {
            let token = decode_base64(word).ok_or_else(|| {
                VocabularyError::Malformed(format!("token {offset} is not base64"))
            })?;
            let rank = first
                .checked_add(
                    Rank::try_from(offset)
                        .map_err(|_| VocabularyError::Malformed("too many tokens".into()))?,
                )
                .ok_or_else(|| VocabularyError::Malformed("rank overflow".into()))?;
            if encoder.insert(token, rank).is_some() {
                return Err(VocabularyError::Malformed(format!(
                    "token {offset} repeats an earlier token"
                )));
            }
        }
        let bpe = CoreBPE::new(encoder, vocabulary.special_tokens, &vocabulary.pat_str)
            .map_err(|error| VocabularyError::Malformed(error.to_string()))?;
        Ok(Self { bpe })
    }
}

/// Standard-alphabet base64 (padding optional).
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for c in text.bytes().filter(|c| *c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// A counter chosen for a model, with what it is.
pub struct Chosen {
    /// The counter.
    pub counter: Box<dyn TokenCounter>,
    /// Which tokenizer it is.
    pub method: CountingMethod,
    /// Why its counts are (or are not) estimates.
    pub reason: CountingReason,
}

/// The tokenizers of a proxy: the Claude vocabulary is read once, on first use.
pub struct Tokenizers {
    claude: OnceLock<Option<&'static ClaudeLegacyBpe>>,
}

impl Default for Tokenizers {
    fn default() -> Self {
        Self::new()
    }
}

impl Tokenizers {
    /// Tokenizers that read the vendored Claude vocabulary on first use.
    pub fn new() -> Self {
        Self {
            claude: OnceLock::new(),
        }
    }

    fn claude(&self) -> Option<&'static ClaudeLegacyBpe> {
        *self.claude.get_or_init(|| {
            match ClaudeLegacyBpe::from_json(ah_llm_cost::tokenizer_data::CLAUDE_LEGACY_BPE_JSON) {
                // The vocabulary lives for the process: the counter is shared by
                // every computation, and rebuilding its regexes per ask would cost
                // more than the leak of one vocabulary.
                Ok(bpe) => Some(&*Box::leak(Box::new(bpe))),
                Err(error) => {
                    tracing::warn!(%error, "the legacy Claude vocabulary cannot be read; counting Claude requests by the scaled estimate");
                    None
                }
            }
        })
    }

    /// The counter for a request that named `model`.
    pub fn choose(&self, model: &str) -> Chosen {
        match family_of(model) {
            Family::OpenAi => match tiktoken_encoding(&model.trim().to_ascii_lowercase()) {
                Some(tokenizer) => match tiktoken_rs::bpe_for_tokenizer(tokenizer) {
                    Ok(bpe) => Chosen {
                        counter: Box::new(Tiktoken(bpe)),
                        method: CountingMethod::Tiktoken,
                        reason: CountingReason::Ok,
                    },
                    Err(_) => scaled(CountingReason::UnsupportedModel),
                },
                // An OpenAI model newer than the pinned tiktoken table.
                None => scaled(CountingReason::UnsupportedModel),
            },
            Family::Claude => match self.claude() {
                Some(bpe) => Chosen {
                    counter: Box::new(ClaudeCounter(bpe)),
                    method: CountingMethod::ClaudeLegacyBpe,
                    reason: CountingReason::Proportional,
                },
                None => scaled(CountingReason::NoTokenizer),
            },
            // By operator decision (2026-11-11) no Gemma tokenizer is bundled
            // (LRC-AREQ4, "Tokenizer sources"), so every Gemini model is counted
            // by the scaled estimate.
            Family::Gemini | Family::Other => scaled(CountingReason::NoTokenizer),
        }
    }
}

struct ClaudeCounter(&'static ClaudeLegacyBpe);

impl TokenCounter for ClaudeCounter {
    fn count(&self, text: &str) -> u64 {
        self.0.count(text)
    }
}

fn scaled(reason: CountingReason) -> Chosen {
    Chosen {
        counter: Box::new(CharsOverFour),
        method: CountingMethod::Estimated,
        reason,
    }
}

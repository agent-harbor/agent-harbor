// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The offline tokenizer data of the context breakdown and the record of
//! where each tokenizer comes from (`specs/LLM-Request-Capture.md` LRC-AREQ4,
//! "Tokenizer sources").
//!
//! Counting makes no network call and fetches no tokenizer data at run time:
//! every tokenizer's data is in the build. OpenAI's encodings come embedded in
//! the `tiktoken-rs` crate (pinned by `Cargo.lock`); the legacy Claude BPE
//! vocabulary is vendored under `data/tokenizers/claude-legacy-bpe/` with its
//! licence beside it; no Gemma SentencePiece model ships while the operator's
//! (or counsel's) decision on the Gemma Terms of Use is open, so Gemini is
//! counted by the scaled estimate. `data/tokenizers/THIRD-PARTY.md` records
//! each source, version, hash and licence, and `tokenizer_data_tests` check
//! the build against it.

/// The note that records each tokenizer's source, version, hash and licence.
pub const THIRD_PARTY_NOTE: &str = include_str!("../data/tokenizers/THIRD-PARTY.md");

/// The legacy Claude BPE vocabulary: `claude.json` of `@anthropic-ai/tokenizer`
/// (`bpe_ranks`, `special_tokens` and `pat_str`), vendored at the version and
/// hash [`THIRD_PARTY_NOTE`] records. Only with the `tokenizer-data` feature.
#[cfg(feature = "tokenizer-data")]
pub static CLAUDE_LEGACY_BPE_JSON: &[u8] =
    include_bytes!("../data/tokenizers/claude-legacy-bpe/claude.json");

#[cfg(test)]
#[path = "tokenizer_data_tests.rs"]
mod tests;

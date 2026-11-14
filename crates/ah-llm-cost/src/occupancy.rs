// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Context occupancy (`specs/LLM-Request-Capture.md` LRC-AREQ3).
//!
//! A session's context occupancy is its last `main` request's
//! `input + cache_read + cache_write + output` tokens over the context window
//! of the model that served it. Subagent, compaction and auxiliary requests
//! do not change it; after a compaction it is the size of the first main
//! request that follows. It is read off the session's [`UsageLedger`], never
//! summed over turns: a turn sum over-counts (every request re-sends the
//! conversation) and, for Anthropic, a turn's input count omits the cached
//! prompt.
//!
//! The window is, in order: the usage record's own `contextWindowTokens`
//! (the holder of the request decided it, so a request that asked for the 1M
//! window by a beta header on a 200K model is measured against 1M;
//! [`effective_context_window`] is what the holder runs), the price table's
//! `context_window` column ([`PriceTable::context_window`]), then
//! [`DEFAULT_CONTEXT_WINDOW_TOKENS`], as LRC-AREQ3 says.
//!
//! What LRC-AREQ4 adds (the share of each prompt part, the cache lifetime and
//! the cost if cold) is computed by the proxy that holds the plaintext and is
//! not here; the session's compactions with the occupancy before and after
//! each ([`compactions`]) need only the ledger.

use crate::live_usage::{RequestRole, UsageLedger, UsageRecord};
use crate::prices::PriceTable;
use crate::usage::UsageBreakdown;

/// The window a model without a `context_window` in the price table is
/// measured against (LRC-AREQ3: "200K when unknown").
pub const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;

/// The window of a `[1m]` model variant (Claude Code's `sonnet[1m]`,
/// `claude-sonnet-4-5[1m]`): the 1M-token context of the model named before
/// the suffix.
pub const ONE_MILLION_CONTEXT_WINDOW_TOKENS: u64 = 1_000_000;

/// The suffix that names a model's 1M-token variant.
pub const ONE_MILLION_VARIANT_SUFFIX: &str = "[1m]";

/// The `anthropic-beta` value prefix that asks for the 1M-token window
/// (`context-1m-2025-08-07`): <https://docs.anthropic.com/en/docs/build-with-claude/context-windows>.
pub const ONE_MILLION_BETA_PREFIX: &str = "context-1m-";

/// Where a model's context window came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowBasis {
    /// The usage record's own `contextWindowTokens`.
    Record,
    /// The price table's `context_window` for the model's row.
    Catalog,
    /// The model id names its `[1m]` variant.
    OneMillionVariant,
    /// Not known: [`DEFAULT_CONTEXT_WINDOW_TOKENS`].
    Default,
}

/// A model's context window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextWindow {
    /// Tokens.
    pub tokens: u64,
    /// Where [`Self::tokens`] came from.
    pub basis: WindowBasis,
}

impl PriceTable {
    /// The context window of `model` (LRC-AREQ3): 1M for a `[1m]` variant,
    /// else its row's `context_window` (matched as prices are, whatever the
    /// row's `valid_until`: a window does not expire with a price), else
    /// [`DEFAULT_CONTEXT_WINDOW_TOKENS`].
    pub fn context_window(&self, model: &str) -> ContextWindow {
        let trimmed = model.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.ends_with(ONE_MILLION_VARIANT_SUFFIX) {
            return ContextWindow {
                tokens: ONE_MILLION_CONTEXT_WINDOW_TOKENS,
                basis: WindowBasis::OneMillionVariant,
            };
        }
        match self.find(trimmed, None).and_then(|(_, row)| row.context_window) {
            Some(tokens) => ContextWindow {
                tokens,
                basis: WindowBasis::Catalog,
            },
            None => ContextWindow {
                tokens: DEFAULT_CONTEXT_WINDOW_TOKENS,
                basis: WindowBasis::Default,
            },
        }
    }
}

/// The window a request ran with, as the component that holds the request
/// decides it for the usage record's `contextWindowTokens` (LRC-AREQ1, "The
/// effective context window"): 1,000,000 when the request asked for the 1M
/// window (a `context-1m-*` value among the comma-separated values of its
/// `anthropic-beta` header(s), or a model id ending in `[1m]`), else the price
/// table's `context_window` for the model, else `None` (the field is left
/// absent, and readers fall back to the default).
///
/// `anthropic_beta` is every `anthropic-beta` header value of the request.
pub fn effective_context_window<'a>(
    table: &PriceTable,
    model: &str,
    anthropic_beta: impl IntoIterator<Item = &'a str>,
) -> Option<u64> {
    let asked_for_1m = anthropic_beta.into_iter().any(|header| {
        header
            .split(',')
            .any(|beta| beta.trim().to_ascii_lowercase().starts_with(ONE_MILLION_BETA_PREFIX))
    });
    if asked_for_1m {
        return Some(ONE_MILLION_CONTEXT_WINDOW_TOKENS);
    }
    let window = table.context_window(model);
    (window.basis != WindowBasis::Default).then_some(window.tokens)
}

/// The tokens one request occupies: every input token, cached or not, plus
/// its output (LRC-AREQ3).
pub fn occupied_tokens(breakdown: &UsageBreakdown) -> u64 {
    breakdown.prompt().saturating_add(breakdown.output)
}

/// `tokens` over `window` in whole percent, rounded, at most 100 (a request
/// larger than the window it is measured against reads as full).
pub fn occupancy_percent(tokens: u64, window: u64) -> u8 {
    if window == 0 {
        return 0;
    }
    let percent = (u128::from(tokens) * 100 + u128::from(window) / 2) / u128::from(window);
    u8::try_from(percent.min(100)).unwrap_or(100)
}

/// The context occupancy of one main request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextOccupancy {
    /// The request it was measured on.
    pub request_id: String,
    /// The model that served it.
    pub model: String,
    /// Its usage by billing category: the cached (`cache_read`), written
    /// (`cache_write_*`) and uncached shares of the prompt, and the output.
    pub breakdown: UsageBreakdown,
    /// `input + cache_read + cache_write + output`.
    pub tokens: u64,
    /// The model's window.
    pub window: ContextWindow,
    /// [`Self::tokens`] over the window, whole percent, at most 100.
    pub percent: u8,
    /// Whether the request's output was estimated (a cut stream).
    pub estimated: bool,
    /// When the request completed, Unix milliseconds (0 when unknown).
    pub completed_at_ms: u64,
}

impl ContextOccupancy {
    /// The occupancy of `record` against its window: the record's own first
    /// (LRC-AREQ1), else the model's.
    pub fn of(record: &UsageRecord, table: &PriceTable) -> Self {
        let breakdown = record.breakdown();
        let tokens = occupied_tokens(&breakdown);
        let window = match record.context_window_tokens.filter(|tokens| *tokens > 0) {
            Some(tokens) => ContextWindow {
                tokens,
                basis: WindowBasis::Record,
            },
            None => table.context_window(&record.model),
        };
        Self {
            request_id: record.request_id.clone(),
            model: record.model.clone(),
            breakdown,
            tokens,
            window,
            percent: occupancy_percent(tokens, window.tokens),
            estimated: record.estimated,
            completed_at_ms: record.completed_at_ms,
        }
    }
}

/// The ledger's records in the order their requests completed (ties: the
/// order they were first seen), as [`UsageLedger::last_of`] orders them.
fn by_completion(ledger: &UsageLedger) -> Vec<&UsageRecord> {
    let mut records: Vec<(usize, &UsageRecord)> = ledger.records().iter().enumerate().collect();
    records.sort_by_key(|(index, record)| (record.completed_at_ms, *index));
    records.into_iter().map(|(_, record)| record).collect()
}

/// Whether `record` can be measured: a main request that reported usage. A
/// main request that reported none (an error answer) says nothing about the
/// context and does not replace the last measured one.
pub fn measurable_main(record: &UsageRecord) -> bool {
    record.role == RequestRole::Main && record.usage.is_some()
}

/// The session's context occupancy (LRC-AREQ3): that of its last main
/// request that reported usage, by completion time; `None` before one.
pub fn context_occupancy(ledger: &UsageLedger, table: &PriceTable) -> Option<ContextOccupancy> {
    by_completion(ledger)
        .into_iter()
        .rev()
        .find(|record| measurable_main(record))
        .map(|record| ContextOccupancy::of(record, table))
}

/// One compaction of the session, with the occupancy before and after it
/// (LRC-AREQ4: "The session's compactions are listed with the occupancy
/// before and after each").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionOccupancy {
    /// The compaction request's id.
    pub request_id: String,
    /// When it completed, Unix milliseconds (0 when unknown).
    pub completed_at_ms: u64,
    /// The last main request that completed before it; `None` when none did.
    pub before: Option<ContextOccupancy>,
    /// The first main request that completed after it; `None` until one has.
    pub after: Option<ContextOccupancy>,
}

/// The session's compactions in the order they completed, each with the
/// occupancy of the main request before and after it.
pub fn compactions(ledger: &UsageLedger, table: &PriceTable) -> Vec<CompactionOccupancy> {
    let ordered = by_completion(ledger);
    ordered
        .iter()
        .enumerate()
        .filter(|(_, record)| record.role == RequestRole::Compaction)
        .map(|(at, record)| CompactionOccupancy {
            request_id: record.request_id.clone(),
            completed_at_ms: record.completed_at_ms,
            before: ordered[..at]
                .iter()
                .rev()
                .find(|r| measurable_main(r))
                .map(|r| ContextOccupancy::of(r, table)),
            after: ordered[at + 1..]
                .iter()
                .find(|r| measurable_main(r))
                .map(|r| ContextOccupancy::of(r, table)),
        })
        .collect()
}

#[cfg(test)]
#[path = "occupancy_tests.rs"]
mod tests;

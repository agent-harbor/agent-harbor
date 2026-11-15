// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The context breakdown of one request
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4; wire form
//! `specs/REST-Service/API.md` § Context Breakdown).
//!
//! The component that holds a request's plaintext computes the breakdown of
//! its last `main` request on demand: a partition of the prompt into
//! `system`, `tools`, `memory` and `messages` that sums exactly to the
//! provider's prompt tokens, the tool sets, the files still in the context
//! with their line ranges ([`crate::context_files`]), the largest
//! contributors, and the cache state and cost if cold.
//!
//! This module is wire-free and does no I/O: it takes the request body, the
//! provider's usage for it and a [`TokenCounter`], and returns a
//! [`CountedBreakdown`] that holds nothing time-dependent. The holder caches
//! that per `(session, requestId)` and calls [`CountedBreakdown::answer`] at
//! each ask, which recomputes the cache-expiry and cost fields at the moment
//! of the answer (they depend on the time and the price table, not on the
//! counted text). Both never carry request or response text: only counts,
//! labels, paths and ranges.
//!
//! **Counting** is offline and is the caller's choice of [`TokenCounter`]
//! (tiktoken, the legacy Claude BPE, or [`CharsOverFour`], the scaled
//! estimate). A counter that is not the provider's own makes every count a
//! proportional estimate: the four parts are scaled to the provider's prompt
//! tokens by the largest-remainder method ([`largest_remainder`]), so the
//! provider's total is exact and each part is the counter's share of it.
//! Tool sets, files and other contributors use the same factor, rounded
//! independently and clamped inside their part.
//!
//! **Budget.** The computation stops counting at a deadline ([`Budget`]); any
//! fragment not yet counted is estimated from the counted fragment that
//! contains it and the answer says so (`reason: budget`).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context_files::{Agent, Extraction, FileContext, LineRange, extract};
use crate::context_request::{Attachment, ItemKind, RequestError, RequestSections, ToolDef};
use crate::occupancy::WindowBasis;
use crate::prices::PriceTable;
use crate::prompt::{cache_points, flatten_request};
use crate::usage::{UsageBreakdown, UsageDialect};

/// The whole computation stops counting after this long (LRC-AREQ4).
pub const COMPUTATION_BUDGET: Duration = Duration::from_secs(30);
/// The most files an answer lists; the rest are summed in `filesOmitted`.
pub const FILES_MAX: usize = 200;
/// The most ranges an answer lists per file.
pub const RANGES_PER_FILE_MAX: usize = 64;
/// The most largest-contributor items an answer lists.
pub const LARGEST_ITEMS_MAX: usize = 10;
/// The most bytes an answer's JSON may take (API.md § Context Breakdown).
pub const ANSWER_BYTES_MAX: usize = 256 * 1024;

/// The most tokens one image attachment is estimated to take: Anthropic scales
/// an image to at most about 1.15 megapixels, at roughly one token per 750
/// pixels, which is about 1,600 tokens
/// (<https://docs.anthropic.com/en/docs/build-with-claude/vision#calculate-image-costs>).
pub const IMAGE_TOKENS_MAX: u64 = 1_600;
/// Pixels per token in that estimate.
const IMAGE_PIXELS_PER_TOKEN: u64 = 750;

// ---------------------------------------------------------------------------
// Counting
// ---------------------------------------------------------------------------

/// A source of token counts for a fragment of text, framing tokens ignored.
pub trait TokenCounter: Send + Sync {
    /// The number of tokens `text` takes.
    fn count(&self, text: &str) -> u64;
}

/// The scaled estimate: the text's characters divided by 4, rounded up. The
/// counter of any family with no tokenizer in the build.
#[derive(Debug, Clone, Copy, Default)]
pub struct CharsOverFour;

impl TokenCounter for CharsOverFour {
    fn count(&self, text: &str) -> u64 {
        (text.chars().count() as u64).div_ceil(4)
    }
}

/// Which counter produced the counts (`counting.method` of the answer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountingMethod {
    /// OpenAI's tiktoken, locally.
    #[serde(rename = "tiktoken")]
    Tiktoken,
    /// The legacy Claude BPE vocabulary.
    #[serde(rename = "claude-legacy-bpe")]
    ClaudeLegacyBpe,
    /// Characters divided by 4, rounded up.
    #[serde(rename = "estimated")]
    Estimated,
}

/// Why counts are estimates (`counting.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CountingReason {
    /// The tokenizer is the provider's own: the counts are exact.
    #[serde(rename = "ok")]
    Ok,
    /// The tokenizer is not the model's own: each part is a proportional
    /// share of the provider's exact prompt total.
    #[serde(rename = "proportional")]
    Proportional,
    /// The family has no tokenizer in the build, or its licence is unsettled.
    #[serde(rename = "no_tokenizer")]
    NoTokenizer,
    /// A model newer than the pinned tiktoken table.
    #[serde(rename = "unsupported_model")]
    UnsupportedModel,
    /// The 30-second limit ran out.
    #[serde(rename = "budget")]
    Budget,
}

/// A counter with what it is, for the answer's `counting` object.
#[derive(Clone, Copy)]
pub struct Counting<'a> {
    /// The counter.
    pub counter: &'a dyn TokenCounter,
    /// Which one it is.
    pub method: CountingMethod,
    /// Why its counts are (or are not) estimates; [`CountingReason::Ok`] only
    /// for the provider's own tokenizer.
    pub reason: CountingReason,
}

impl<'a> Counting<'a> {
    /// The scaled estimate for a model with no tokenizer in the build.
    pub fn scaled(reason: CountingReason) -> Counting<'static> {
        static ESTIMATE: CharsOverFour = CharsOverFour;
        Counting {
            counter: &ESTIMATE,
            method: CountingMethod::Estimated,
            reason,
        }
    }

    fn exact(&self) -> bool {
        self.reason == CountingReason::Ok
    }
}

/// The time the computation may still take.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    deadline: Instant,
}

impl Budget {
    /// A budget that runs out `after` from now.
    pub fn new(after: Duration) -> Self {
        Self {
            deadline: Instant::now() + after,
        }
    }

    /// A budget that has already run out.
    pub fn spent() -> Self {
        Self {
            deadline: Instant::now(),
        }
    }

    /// Whether it has run out.
    pub fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::new(COMPUTATION_BUDGET)
    }
}

// ---------------------------------------------------------------------------
// The answer's types (the REST contract's `ContextBreakdown`, by JSON)
// ---------------------------------------------------------------------------

/// The effective context window of the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    /// Tokens.
    pub tokens: u64,
    /// `record`, `catalog` or `default`.
    pub source: String,
}

/// A token count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    /// Tokens.
    pub tokens: u64,
}

/// How the counts were made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CountingInfo {
    /// The tokenizer.
    pub method: CountingMethod,
    /// Whether the counts are estimates.
    pub estimated: bool,
    /// Why.
    pub reason: CountingReason,
    /// The provider's prompt tokens over the sum of the counts, before the
    /// parts were rescaled.
    pub scale: f64,
}

/// The four kinds of part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PartKind {
    /// The system prompt.
    System,
    /// Tool definitions.
    Tools,
    /// Memory files and the reminders injected with them.
    Memory,
    /// Everything else the conversation carries.
    Messages,
}

/// One part of the prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    /// Which part.
    pub kind: PartKind,
    /// Its tokens (the four sum to the provider's prompt tokens).
    pub tokens: u64,
    /// Whether the count is an estimate.
    pub estimated: bool,
}

/// One source of tool definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSet {
    /// `built-in` or `mcp__<server>`.
    pub label: String,
    /// Its tokens.
    pub tokens: u64,
    /// The number of definitions.
    pub tools: u32,
}

/// One range of lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeInfo {
    /// First line, one-based.
    pub start: u32,
    /// Last line, inclusive.
    pub end: u32,
}

/// One file still in the context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    /// The path as the agent gave it.
    pub path: String,
    /// Its tokens.
    pub tokens: u64,
    /// The ranges present (at most 64); `null` when unknown.
    pub ranges: Option<Vec<RangeInfo>>,
    /// Whether more ranges existed than are listed.
    pub ranges_truncated: bool,
    /// How it got into the context.
    pub access: Vec<String>,
    /// The calls (or injections) that put it there.
    pub calls: u32,
    /// Whether the count is an estimate.
    pub estimated: bool,
}

/// The files the 200-entry (or size) bound dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FilesOmitted {
    /// How many.
    pub count: u32,
    /// Their tokens.
    pub tokens: u64,
}

/// Tool results no extractor attributes to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OtherToolResults {
    /// Their tokens.
    pub tokens: u64,
    /// How many.
    pub count: u32,
}

/// One of the largest contributors to the context, named by what it is and
/// where it is, never by its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LargestItem {
    /// A tool result.
    #[serde(rename_all = "camelCase")]
    ToolResult {
        /// The tool.
        tool: String,
        /// The one-based conversation turn.
        turn: u32,
        /// Its tokens.
        tokens: u64,
        /// Whether the count is an estimate.
        estimated: bool,
    },
    /// An image or document.
    #[serde(rename_all = "camelCase")]
    Attachment {
        /// The media type.
        media_type: String,
        /// The one-based conversation turn.
        turn: u32,
        /// Its tokens.
        tokens: u64,
        /// Whether the count is an estimate.
        estimated: bool,
    },
}

impl LargestItem {
    fn tokens(&self) -> u64 {
        match self {
            Self::ToolResult { tokens, .. } | Self::Attachment { tokens, .. } => *tokens,
        }
    }
}

/// The cache lifetime in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheLifetime {
    /// Five minutes.
    #[serde(rename = "5m")]
    FiveMinutes,
    /// One hour.
    #[serde(rename = "1h")]
    OneHour,
    /// The provider's single automatic lifetime (OpenAI, Gemini).
    #[serde(rename = "default")]
    Default,
    /// Not known.
    #[serde(rename = "unknown")]
    Unknown,
}

/// The request's cache shares and the state of its cache entry at the moment
/// of the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheInfo {
    /// Input read from the cache.
    pub read_tokens: u64,
    /// Input written to a 5-minute entry.
    pub write5m_tokens: u64,
    /// Input written to a 1-hour entry.
    pub write1h_tokens: u64,
    /// Input written at the provider's single lifetime.
    pub write_default_tokens: u64,
    /// Input billed at the base rate (`UsageBreakdown::uncached_input`).
    pub uncached_tokens: u64,
    /// The lifetime in use.
    pub lifetime: CacheLifetime,
    /// The time left at `answeredAtMs`, by the holder's own observation;
    /// absent when the lifetime is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_ms: Option<u64>,
    /// Whether the entry's lifetime has passed.
    pub expired: bool,
}

/// What the answer's cost was priced against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PriceBasis {
    /// The price table's version.
    pub table_version: String,
    /// The model's row.
    pub model: String,
}

/// The context breakdown of one request (the REST contract's body).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdown {
    /// The Agent Harbor session.
    pub session_id: String,
    /// The provider request it describes.
    pub request_id: String,
    /// The model that served it.
    pub model: String,
    /// When this answer was made, Unix ms, the holder's clock.
    pub answered_at_ms: u64,
    /// When the parts were counted.
    pub computed_at_ms: u64,
    /// The effective context window.
    pub window: WindowInfo,
    /// The provider-reported prompt tokens.
    pub prompt: Tokens,
    /// The provider-reported output tokens.
    pub output: Tokens,
    /// How the counts were made.
    pub counting: CountingInfo,
    /// The four parts, in order.
    pub parts: Vec<Part>,
    /// The tools part by source.
    pub tool_sets: Vec<ToolSet>,
    /// The files still in the context, by descending tokens.
    pub files: Vec<FileEntry>,
    /// The files not listed.
    pub files_omitted: FilesOmitted,
    /// The tool results no extractor attributes.
    pub other_tool_results: OtherToolResults,
    /// The largest tool results and attachments.
    pub largest_items: Vec<LargestItem>,
    /// The cache.
    pub cache: CacheInfo,
    /// The next request's cost if the cache went cold, millionths of a dollar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_if_cold_micro_usd: Option<u64>,
    /// What it was priced against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price_basis: Option<PriceBasis>,
}

// ---------------------------------------------------------------------------
// Reconciliation
// ---------------------------------------------------------------------------

/// Scale `weights` to sum to exactly `total` by the largest-remainder method
/// (Hamilton's): each gets the floor of its proportional share, and the
/// remainder goes to the largest fractional parts, ties to the earlier index.
/// All-zero weights give everything to the last index (so the sum is still
/// exact); no weights give no shares.
pub fn largest_remainder(weights: &[u64], total: u64) -> Vec<u64> {
    if weights.is_empty() {
        return Vec::new();
    }
    let sum: u128 = weights.iter().map(|w| u128::from(*w)).sum();
    if sum == 0 {
        let mut shares = vec![0; weights.len()];
        *shares.last_mut().expect("non-empty") = total;
        return shares;
    }
    let mut shares: Vec<u64> = Vec::with_capacity(weights.len());
    let mut remainders: Vec<(u128, usize)> = Vec::with_capacity(weights.len());
    for (index, weight) in weights.iter().enumerate() {
        let product = u128::from(*weight) * u128::from(total);
        shares.push(u64::try_from(product / sum).unwrap_or(u64::MAX));
        remainders.push((product % sum, index));
    }
    let assigned: u64 = shares.iter().sum();
    let mut left = total.saturating_sub(assigned);
    // Largest remainder first; ties to the earlier index.
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, index) in remainders {
        if left == 0 {
            break;
        }
        shares[index] += 1;
        left -= 1;
    }
    shares
}

/// Reduce `values` so they total at most `cap`: unchanged when they already
/// do, else scaled down by the largest-remainder method.
fn clamp_total(values: &mut [u64], cap: u64) {
    let sum: u128 = values.iter().map(|v| u128::from(*v)).sum();
    if sum <= u128::from(cap) {
        return;
    }
    let scaled = largest_remainder(values, cap);
    values.copy_from_slice(&scaled);
}

fn rescale(count: u64, factor: f64) -> u64 {
    (count as f64 * factor).round() as u64
}

// ---------------------------------------------------------------------------
// The computation
// ---------------------------------------------------------------------------

/// Why a breakdown cannot be computed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BreakdownError {
    /// The body is not a request of a known provider dialect.
    #[error("the held body is not a JSON request of a known provider dialect")]
    Unparseable(#[from] RequestError),
    /// The provider reported no prompt tokens for the request, so there is
    /// nothing to reconcile the counts to (refused, never answered with
    /// zeros).
    #[error("the provider reported no prompt tokens for the request")]
    NoPromptTokens,
}

/// What the computation needs to know of the request.
pub struct BreakdownInput<'a> {
    /// The Agent Harbor session.
    pub session_id: &'a str,
    /// The provider's id of the request.
    pub request_id: &'a str,
    /// The model that served it.
    pub model: &'a str,
    /// The request body.
    pub body: &'a [u8],
    /// The dialect of the request path.
    pub dialect: UsageDialect,
    /// The agent that sent it.
    pub agent: Agent,
    /// The provider's usage for it.
    pub usage: UsageBreakdown,
    /// The effective context window and where it came from.
    pub window_tokens: u64,
    /// See [`Self::window_tokens`].
    pub window_basis: WindowBasis,
    /// When the request's response completed, Unix ms, the holder's clock
    /// (the cache entry was written or refreshed then).
    pub completed_at_ms: u64,
    /// The holder's clock now, for `computedAtMs`.
    pub now_ms: u64,
}

/// A computed breakdown without its time-dependent fields: what the holder
/// caches per `(session, requestId)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CountedBreakdown {
    session_id: String,
    request_id: String,
    model: String,
    computed_at_ms: u64,
    window: WindowInfo,
    prompt: u64,
    output: u64,
    counting: CountingInfo,
    parts: Vec<Part>,
    tool_sets: Vec<ToolSet>,
    files: Vec<FileEntry>,
    files_omitted: FilesOmitted,
    other_tool_results: OtherToolResults,
    largest_items: Vec<LargestItem>,
    usage: UsageBreakdown,
    cache_lifetime: CacheLifetime,
    cache_lifetime_secs: Option<u64>,
    completed_at_ms: u64,
}

/// A fragment's count and whether it is an estimate.
#[derive(Clone, Copy)]
struct Counted {
    tokens: u64,
    estimated: bool,
}

/// Counts fragments under a [`Budget`], estimating what the budget leaves
/// uncounted from the fragment that contains it.
struct Counter<'a> {
    counting: Counting<'a>,
    budget: &'a Budget,
    budget_hit: bool,
}

impl Counter<'_> {
    /// Count `text`; once the budget is spent, estimate it from `container`
    /// (the tokens and characters of the counted fragment that holds it), or by
    /// characters over four when there is none.
    fn count(&mut self, text: &str, container: Option<(u64, usize)>) -> Counted {
        if self.budget.expired() {
            self.budget_hit = true;
            let chars = text.chars().count();
            let tokens = match container {
                Some((tokens, container_chars)) if container_chars > 0 => {
                    ((tokens as u128 * chars as u128).div_ceil(container_chars as u128)) as u64
                }
                _ => CharsOverFour.count(text),
            };
            return Counted {
                tokens,
                estimated: true,
            };
        }
        Counted {
            tokens: self.counting.counter.count(text),
            estimated: !self.counting.exact(),
        }
    }
}

/// The tokens an attachment is estimated to take (always an estimate).
fn attachment_tokens(attachment: &Attachment) -> u64 {
    if attachment.media_type.starts_with("image/") {
        match attachment.dimensions {
            Some((width, height)) => (u64::from(width) * u64::from(height))
                .div_ceil(IMAGE_PIXELS_PER_TOKEN)
                .clamp(1, IMAGE_TOKENS_MAX),
            None => IMAGE_TOKENS_MAX,
        }
    } else {
        // A document: the scaled estimate over its payload as carried.
        (attachment.payload_bytes as u64).div_ceil(4)
    }
}

/// The tool set label of a tool name: `mcp__<server>` for Claude Code's (and
/// Codex's) `mcp__<server>__<tool>` convention, else `built-in`.
pub fn tool_set_label(name: &str) -> String {
    match name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
        Some((server, tool)) if !server.is_empty() && !tool.is_empty() => format!("mcp__{server}"),
        _ => "built-in".to_string(),
    }
}

fn range_infos(ranges: &[LineRange]) -> (Vec<RangeInfo>, bool) {
    let truncated = ranges.len() > RANGES_PER_FILE_MAX;
    let listed = ranges
        .iter()
        .take(RANGES_PER_FILE_MAX)
        .map(|range| RangeInfo {
            start: range.start,
            end: range.end,
        })
        .collect();
    (listed, truncated)
}

/// Compute the breakdown of a request.
pub fn compute(
    input: &BreakdownInput<'_>,
    counting: Counting<'_>,
    budget: &Budget,
) -> Result<CountedBreakdown, BreakdownError> {
    let prompt_tokens = input.usage.prompt();
    if prompt_tokens == 0 {
        return Err(BreakdownError::NoPromptTokens);
    }
    let request: Value = serde_json::from_slice(input.body).map_err(|_| RequestError::NotJson)?;
    let sections = RequestSections::from_request(input.dialect, &request)?;
    let extraction = extract(input.agent, &sections);

    let mut counter = Counter {
        counting,
        budget,
        budget_hit: false,
    };

    // ---- the five whole-request fragments --------------------------------
    let system_text = sections.system.join("\n");
    let tools_text = sections
        .tools
        .iter()
        .map(|tool| tool.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let memory_text = extraction
        .memory_items
        .iter()
        .filter_map(|index| sections.items.get(*index))
        .map(|item| item.kind.counted_text())
        .collect::<Vec<_>>()
        .join("\n");
    let mut messages_text = String::new();
    let mut attachment_estimate = 0u64;
    for (index, item) in sections.items.iter().enumerate() {
        if extraction.memory_items.contains(&index) {
            continue;
        }
        if let ItemKind::Attachment(attachment) = &item.kind {
            attachment_estimate += attachment_tokens(attachment);
            continue;
        }
        if !messages_text.is_empty() {
            messages_text.push('\n');
        }
        messages_text.push_str(&item.kind.counted_text());
    }
    let whole = [&system_text, &tools_text, &memory_text, &messages_text]
        .iter()
        .map(|text| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let whole_chars = whole.chars().count();
    let whole_count = counter.count(&whole, None);
    let container = Some((whole_count.tokens, whole_chars));

    let system = counter.count(&system_text, container);
    let tools = counter.count(&tools_text, container);
    let memory = counter.count(&memory_text, container);
    let messages_counted = counter.count(&messages_text, container);
    let messages = Counted {
        tokens: messages_counted.tokens + attachment_estimate,
        // An attachment's tokens are always estimates.
        estimated: messages_counted.estimated || attachment_estimate > 0,
    };
    let counts = [system, tools, memory, messages];

    // ---- reconciliation ---------------------------------------------------
    let weights: Vec<u64> = counts.iter().map(|c| c.tokens).collect();
    let sum: u64 = weights.iter().sum();
    let shares = largest_remainder(&weights, prompt_tokens);
    let factor = if sum > 0 {
        prompt_tokens as f64 / sum as f64
    } else {
        0.0
    };
    let kinds = [
        PartKind::System,
        PartKind::Tools,
        PartKind::Memory,
        PartKind::Messages,
    ];
    let parts: Vec<Part> = kinds
        .iter()
        .zip(&shares)
        .zip(&counts)
        .map(|((kind, tokens), counted)| Part {
            kind: *kind,
            tokens: *tokens,
            estimated: counted.estimated,
        })
        .collect();
    let tools_part = shares[1];
    let memory_part = shares[2];
    let messages_part = shares[3];

    // ---- tool sets --------------------------------------------------------
    let tools_container = Some((tools.tokens, tools_text.chars().count()));
    let mut sets: BTreeMap<String, (Vec<&ToolDef>, u64)> = BTreeMap::new();
    for tool in &sections.tools {
        sets.entry(tool_set_label(&tool.name)).or_default().0.push(tool);
    }
    for (_, (defs, tokens)) in sets.iter_mut() {
        let text = defs.iter().map(|tool| tool.text.as_str()).collect::<Vec<_>>().join("\n");
        *tokens = counter.count(&text, tools_container).tokens;
    }
    let mut tool_sets: Vec<ToolSet> = sets
        .into_iter()
        .map(|(label, (defs, tokens))| ToolSet {
            label,
            tokens: rescale(tokens, factor),
            tools: u32::try_from(defs.len()).unwrap_or(u32::MAX),
        })
        .collect();
    // `built-in` first, then the servers by name (the map's order).
    tool_sets.sort_by(|a, b| {
        (a.label != "built-in")
            .cmp(&(b.label != "built-in"))
            .then(a.label.cmp(&b.label))
    });
    let mut set_tokens: Vec<u64> = tool_sets.iter().map(|set| set.tokens).collect();
    clamp_total(&mut set_tokens, tools_part);
    for (set, tokens) in tool_sets.iter_mut().zip(set_tokens) {
        set.tokens = tokens;
    }

    // ---- files ------------------------------------------------------------
    let messages_container = Some((messages_counted.tokens, messages_text.chars().count()));
    let memory_container = Some((memory.tokens, memory_text.chars().count()));
    let file_container = |file: &FileContext| {
        if file.access.contains(&crate::context_files::Access::Memory) {
            memory_container
        } else {
            messages_container
        }
    };
    let mut files: Vec<(&FileContext, u64, bool)> = extraction
        .files
        .iter()
        .map(|file| {
            let mut tokens = 0;
            let mut estimated = !counter.counting.exact();
            for fragment in &file.fragments {
                let counted = counter.count(fragment, file_container(file));
                tokens += counted.tokens;
                estimated |= counted.estimated;
            }
            (file, rescale(tokens, factor), estimated)
        })
        .collect();
    let mut file_tokens: Vec<u64> = files.iter().map(|(_, tokens, _)| *tokens).collect();
    clamp_total(&mut file_tokens, memory_part.saturating_add(messages_part));
    for ((_, tokens, _), clamped) in files.iter_mut().zip(file_tokens) {
        *tokens = clamped;
    }
    files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.path.cmp(&b.0.path)));
    let mut files_omitted = FilesOmitted::default();
    let mut entries: Vec<FileEntry> = Vec::with_capacity(files.len().min(FILES_MAX));
    for (position, (file, tokens, estimated)) in files.into_iter().enumerate() {
        if position >= FILES_MAX {
            files_omitted.count += 1;
            files_omitted.tokens += tokens;
            continue;
        }
        let (ranges, ranges_truncated) = match &file.ranges {
            Some(ranges) => {
                let (listed, truncated) = range_infos(ranges);
                (Some(listed), truncated)
            }
            None => (None, false),
        };
        entries.push(FileEntry {
            path: file.path.clone(),
            tokens,
            ranges,
            ranges_truncated,
            access: file.access.iter().map(|access| access.as_str().to_string()).collect(),
            calls: file.calls,
            estimated,
        });
    }

    // ---- other contributors -------------------------------------------------
    let (other, largest_items) = contributors(
        &extraction,
        &mut counter,
        messages_container,
        factor,
        messages_part,
    );

    let (cache_lifetime, cache_lifetime_secs) =
        cache_lifetime(input.dialect, &request, &input.usage);

    // Estimated unless every count is the provider's own tokenizer's.
    let estimated = counter.budget_hit || !counting.exact() || attachment_estimate > 0;
    let reason = if counter.budget_hit {
        CountingReason::Budget
    } else {
        counting.reason
    };
    let source = match input.window_basis {
        WindowBasis::Record => "record",
        WindowBasis::Catalog | WindowBasis::OneMillionVariant => "catalog",
        WindowBasis::Default => "default",
    };

    Ok(CountedBreakdown {
        session_id: input.session_id.to_string(),
        request_id: input.request_id.to_string(),
        model: input.model.to_string(),
        computed_at_ms: input.now_ms,
        window: WindowInfo {
            tokens: input.window_tokens,
            source: source.to_string(),
        },
        prompt: prompt_tokens,
        output: input.usage.output,
        counting: CountingInfo {
            method: counting.method,
            estimated,
            reason,
            scale: factor,
        },
        parts,
        tool_sets,
        files: entries,
        files_omitted,
        other_tool_results: other,
        largest_items,
        usage: input.usage,
        cache_lifetime,
        cache_lifetime_secs,
        completed_at_ms: input.completed_at_ms,
    })
}

/// The tokens of tool results no extractor attributes, and the ten largest
/// tool results and attachments.
fn contributors(
    extraction: &Extraction,
    counter: &mut Counter<'_>,
    container: Option<(u64, usize)>,
    factor: f64,
    messages_part: u64,
) -> (OtherToolResults, Vec<LargestItem>) {
    let mut other = OtherToolResults::default();
    let mut items: Vec<LargestItem> = Vec::new();
    for result in &extraction.tool_results {
        let counted = counter.count(&result.text, container);
        let tokens = rescale(counted.tokens, factor).min(messages_part);
        if !result.attributed {
            other.count += 1;
            other.tokens += tokens;
        }
        items.push(LargestItem::ToolResult {
            tool: result.tool.clone(),
            turn: result.turn,
            tokens,
            estimated: counted.estimated,
        });
    }
    for attached in &extraction.attachments {
        items.push(LargestItem::Attachment {
            media_type: attached.attachment.media_type.clone(),
            turn: attached.turn,
            tokens: rescale(attachment_tokens(&attached.attachment), factor).min(messages_part),
            estimated: true,
        });
    }
    // The tool results' total is inside the messages part.
    other.tokens = other.tokens.min(messages_part);
    items.sort_by_key(|item| std::cmp::Reverse(item.tokens()));
    items.truncate(LARGEST_ITEMS_MAX);
    (other, items)
}

/// The cache lifetime in use and its length in seconds: what the response's
/// usage says was written (the 1-hour tier wins), else what the request asked
/// for (`cache_control` TTLs; an implicit provider's lifetime).
fn cache_lifetime(
    dialect: UsageDialect,
    request: &Value,
    usage: &UsageBreakdown,
) -> (CacheLifetime, Option<u64>) {
    if usage.cache_write_1h > 0 {
        return (CacheLifetime::OneHour, Some(3600));
    }
    if usage.cache_write_5m > 0 {
        return (CacheLifetime::FiveMinutes, Some(300));
    }
    let dialect = match dialect {
        UsageDialect::Unknown => RequestSections::from_request(dialect, request)
            .map(|sections| sections.dialect)
            .unwrap_or(UsageDialect::Unknown),
        known => known,
    };
    let flat = flatten_request(dialect, request);
    let points = cache_points(dialect, &flat);
    let longest = points.iter().map(|point| point.lifetime_secs).max();
    match dialect {
        UsageDialect::AnthropicMessages => match longest {
            Some(secs) if secs >= 3600 => (CacheLifetime::OneHour, Some(secs)),
            Some(secs) => (CacheLifetime::FiveMinutes, Some(secs)),
            None => (CacheLifetime::Unknown, None),
        },
        UsageDialect::OpenAiChatCompletions
        | UsageDialect::OpenAiResponses
        | UsageDialect::GeminiGenerateContent => match longest {
            Some(secs) => (CacheLifetime::Default, Some(secs)),
            None => (CacheLifetime::Unknown, None),
        },
        UsageDialect::Unknown => (CacheLifetime::Unknown, None),
    }
}

impl CountedBreakdown {
    /// The answer at `now_ms` (the holder's clock): the counted fields as they
    /// were, and the cache state and cost-if-cold recomputed from the usage,
    /// the time and the price table.
    pub fn answer(&self, now_ms: u64, table: Option<&PriceTable>) -> ContextBreakdown {
        let usage = &self.usage;
        let (expires_in_ms, expired) = match self.cache_lifetime_secs {
            Some(secs) => {
                let expires_at = self.completed_at_ms.saturating_add(secs.saturating_mul(1000));
                let left = expires_at.saturating_sub(now_ms);
                (Some(left), left == 0)
            }
            None => (None, false),
        };
        let (cost, basis) = self.cost_if_cold(table);
        let mut answer = ContextBreakdown {
            session_id: self.session_id.clone(),
            request_id: self.request_id.clone(),
            model: self.model.clone(),
            answered_at_ms: now_ms,
            computed_at_ms: self.computed_at_ms,
            window: self.window.clone(),
            prompt: Tokens {
                tokens: self.prompt,
            },
            output: Tokens {
                tokens: self.output,
            },
            counting: self.counting.clone(),
            parts: self.parts.clone(),
            tool_sets: self.tool_sets.clone(),
            files: self.files.clone(),
            files_omitted: self.files_omitted,
            other_tool_results: self.other_tool_results,
            largest_items: self.largest_items.clone(),
            cache: CacheInfo {
                read_tokens: usage.cache_read,
                write5m_tokens: usage.cache_write_5m,
                write1h_tokens: usage.cache_write_1h,
                write_default_tokens: usage.cache_write_default,
                uncached_tokens: usage.uncached_input,
                lifetime: self.cache_lifetime,
                expires_in_ms,
                expired,
            },
            cost_if_cold_micro_usd: cost,
            price_basis: basis,
        };
        // The body is at most 256 KiB: the smallest files go to `filesOmitted`
        // until it fits.
        while serde_json::to_vec(&answer).map_or(0, |bytes| bytes.len()) > ANSWER_BYTES_MAX {
            let Some(smallest) = answer.files.pop() else {
                break;
            };
            answer.files_omitted.count += 1;
            answer.files_omitted.tokens += smallest.tokens;
        }
        answer
    }

    /// The next request's cost if the cache went cold, millionths of a dollar:
    /// the cacheable prefix (cache-read plus cache-write tokens) at the write
    /// rate of the tier in use, the uncached remainder at the input rate,
    /// output excluded; absent (never 0) for a model the table does not price.
    fn cost_if_cold(&self, table: Option<&PriceTable>) -> (Option<u64>, Option<PriceBasis>) {
        let Some(table) = table else {
            return (None, None);
        };
        let usage = &self.usage;
        let Some(rates) = table.rates(&self.model, usage.prompt(), None) else {
            return (None, None);
        };
        let write_rate = match self.cache_lifetime {
            CacheLifetime::OneHour => rates.cache_write_1h,
            CacheLifetime::FiveMinutes => rates.cache_write_5m,
            CacheLifetime::Default | CacheLifetime::Unknown => rates.cache_write_default,
        };
        let prefix = (usage.cache_read + usage.cache_write()) as f64;
        // Rates are dollars per million tokens, so tokens times rate is
        // millionths of a dollar.
        let micro = prefix * write_rate + usage.uncached_input as f64 * rates.input;
        (
            Some(micro.round() as u64),
            Some(PriceBasis {
                table_version: table.version.clone(),
                model: rates.model,
            }),
        )
    }

    /// The counted parts (for tests and the holder's bookkeeping).
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }
}

#[cfg(test)]
#[path = "context_breakdown_tests.rs"]
mod tests;

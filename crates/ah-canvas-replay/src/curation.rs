// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic secret/hostname/home-path redaction, dead-air detection, and
//! highlight bookmark extraction.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §2
//! (`ICSR-AREQ3`) and §4.3.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ah_credentials::secret_patterns::{find_assigned_secret_spans, find_secret_spans};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ahcf::{CellText, PackedCell, ScreenGrid, cell_attrs};
use crate::manifest::{
    Bookmark, DeadAirSpan, RedactionReport, SemanticEventKind, SessionEntry, ThroughputSeries,
};

/// Bump if the built-in detector rule set changes so `rules_sha256` reflects it.
const DETECTOR_VERSION: &str = "ah-canvas-redactor-v1";

/// Visual replacement style applied to redacted spans.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactionStyle {
    /// Fixed-width solid redaction blocks (`█`) matching exact column width.
    #[default]
    Block,
    /// Fixed-width tagged marker (`[REDACTED:<tag>]`), padded with `█` or
    /// truncated to preserve exact column alignment.
    Tagged,
}

/// Custom literal redaction rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiteralRedactionRule {
    pub category: String,
    pub literal: String,
}

/// Custom regex redaction rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegexRedactionRule {
    pub category: String,
    pub pattern: String,
}

/// Declarative redaction configuration (loadable from `curation.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactionConfig {
    pub enabled: bool,
    pub use_ah_credentials_detectors: bool,
    pub redact_private_ips: bool,
    pub redact_home_paths: bool,
    pub redact_internal_hostnames: bool,
    pub hostnames: Vec<String>,
    pub custom_literals: Vec<LiteralRedactionRule>,
    pub custom_regexes: Vec<RegexRedactionRule>,
    pub style: RedactionStyle,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            use_ah_credentials_detectors: true,
            redact_private_ips: true,
            redact_home_paths: true,
            redact_internal_hostnames: true,
            hostnames: Vec::new(),
            custom_literals: Vec::new(),
            custom_regexes: Vec::new(),
            style: RedactionStyle::Block,
        }
    }
}

impl RedactionConfig {
    /// Disabled redaction pass (passes all decoded grids and metadata verbatim).
    pub fn none() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
}

/// Fleet-wide dead-air detection configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeadAirConfig {
    /// Aggregate PTY throughput below this threshold (bytes/sec) counts as quiet.
    pub max_aggregate_bytes_per_sec: u64,
    /// Minimum contiguous quiet duration (ms) to emit a `DeadAirSpan`.
    pub min_duration_ms: u64,
    /// Advisory playback speed multiplier during quiet spans.
    pub suggested_speed: u32,
}

impl Default for DeadAirConfig {
    fn default() -> Self {
        Self {
            max_aggregate_bytes_per_sec: 64,
            min_duration_ms: 10_000,
            suggested_speed: 200,
        }
    }
}

/// Combined curation configuration (`curation.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurationConfig {
    pub redaction: RedactionConfig,
    pub dead_air: DeadAirConfig,
    /// Curated operator-authored bookmarks merged with auto-extracted bookmarks.
    pub bookmarks: Vec<Bookmark>,
}

impl CurationConfig {
    /// Load `CurationConfig` from a TOML file.
    pub fn from_toml_file(path: &Path) -> Result<Self, CurationError> {
        let text = std::fs::read_to_string(path).map_err(|source| CurationError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&text).map_err(CurationError::TomlParse)
    }
}

/// Curation errors.
#[derive(Debug, thiserror::Error)]
pub enum CurationError {
    #[error("I/O error reading {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse curation TOML: {0}")]
    TomlParse(#[from] toml::de::Error),
    #[error("invalid custom redaction regex `{pattern}`: {source}")]
    InvalidRegex {
        pattern: String,
        #[source]
        source: regex::Error,
    },
}

#[derive(Debug, Clone)]
struct CompiledRule {
    category: String,
    regex: Regex,
}

/// Compiled deterministic redactor safe to share across Rayon worker threads.
#[derive(Debug, Clone)]
pub struct Redactor {
    config: RedactionConfig,
    rules_sha256: String,
    builtin_rules: Vec<CompiledRule>,
    custom_rules: Vec<CompiledRule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MatchSpan {
    start: usize,
    end: usize,
    category: String,
}

impl Redactor {
    /// Compile a [`RedactionConfig`] into a thread-safe deterministic [`Redactor`].
    pub fn new(config: RedactionConfig) -> Result<Self, CurationError> {
        let mut canonical = config.clone();
        canonical.hostnames.sort();
        canonical.hostnames.dedup();
        let canonical_json =
            serde_json::to_vec(&canonical).expect("RedactionConfig serialization is infallible");
        let mut hasher = Sha256::new();
        hasher.update(DETECTOR_VERSION.as_bytes());
        hasher.update(b":");
        hasher.update(&canonical_json);
        let rules_sha256 = hex::encode(hasher.finalize());

        let mut builtin_rules = Vec::new();
        if config.enabled {
            if config.use_ah_credentials_detectors {
                // Bearer tokens (not always caught by ah-credentials alone if short/non-entropy).
                builtin_rules.push(CompiledRule {
                    category: "bearer_tokens".to_owned(),
                    regex: Regex::new(r"(?i)\bBearer\s+([A-Za-z0-9._~+/=-]{12,})").unwrap(),
                });
            }
            if config.redact_private_ips {
                builtin_rules.push(CompiledRule {
                    category: "private_ips".to_owned(),
                    regex: Regex::new(
                        r"\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3})\b",
                    )
                    .unwrap(),
                });
            }
            if config.redact_home_paths {
                builtin_rules.push(CompiledRule {
                    category: "home_paths".to_owned(),
                    regex: Regex::new(
                        r"(?:/Users/[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+|[A-Za-z]:\\Users\\[A-Za-z0-9._-]+)",
                    )
                    .unwrap(),
                });
            }
            if config.redact_internal_hostnames {
                builtin_rules.push(CompiledRule {
                    category: "hostnames".to_owned(),
                    regex: Regex::new(
                        r"\b[a-zA-Z0-9][a-zA-Z0-9-]{1,62}\.(?:internal|local|corp|lan|intranet|private)\b",
                    )
                    .unwrap(),
                });
            }
            for host in &canonical.hostnames {
                if host.is_empty() {
                    continue;
                }
                let escaped = regex::escape(host);
                let pat = format!(r"\b{escaped}\b");
                if let Ok(re) = Regex::new(&pat) {
                    builtin_rules.push(CompiledRule {
                        category: "hostnames".to_owned(),
                        regex: re,
                    });
                }
            }
        }

        let mut custom_rules = Vec::new();
        if config.enabled {
            for lit in &config.custom_literals {
                if lit.literal.is_empty() {
                    continue;
                }
                let re = Regex::new(&regex::escape(&lit.literal)).map_err(|source| {
                    CurationError::InvalidRegex {
                        pattern: lit.literal.clone(),
                        source,
                    }
                })?;
                custom_rules.push(CompiledRule {
                    category: lit.category.clone(),
                    regex: re,
                });
            }
            for rule in &config.custom_regexes {
                let re =
                    Regex::new(&rule.pattern).map_err(|source| CurationError::InvalidRegex {
                        pattern: rule.pattern.clone(),
                        source,
                    })?;
                custom_rules.push(CompiledRule {
                    category: rule.category.clone(),
                    regex: re,
                });
            }
        }

        Ok(Self {
            config,
            rules_sha256,
            builtin_rules,
            custom_rules,
        })
    }

    /// Whether redaction is enabled.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Deterministic SHA-256 hex digest of the active redaction ruleset.
    #[inline]
    pub fn rules_sha256(&self) -> &str {
        &self.rules_sha256
    }

    /// Build a [`RedactionReport`] from accumulated category counts.
    pub fn build_report(&self, counts: BTreeMap<String, u64>) -> RedactionReport {
        RedactionReport {
            applied: self.config.enabled,
            rules_sha256: self.rules_sha256.clone(),
            counts,
        }
    }

    /// Find all non-overlapping redaction spans in `text` (sorted ascending).
    fn find_spans(&self, text: &str) -> Vec<MatchSpan> {
        if !self.config.enabled || text.is_empty() {
            return Vec::new();
        }
        let mut raw: Vec<MatchSpan> = Vec::new();

        if self.config.use_ah_credentials_detectors {
            for span in find_assigned_secret_spans(text) {
                raw.push(MatchSpan {
                    start: span.start,
                    end: span.end,
                    category: normalize_secret_category(span.detector),
                });
            }
            for span in find_secret_spans(text) {
                raw.push(MatchSpan {
                    start: span.start,
                    end: span.end,
                    category: normalize_secret_category(span.detector),
                });
            }
        }

        for rule in self.builtin_rules.iter().chain(self.custom_rules.iter()) {
            if rule.category == "bearer_tokens" {
                for caps in rule.regex.captures_iter(text) {
                    if let Some(m) = caps.get(1) {
                        raw.push(MatchSpan {
                            start: m.start(),
                            end: m.end(),
                            category: rule.category.clone(),
                        });
                    }
                }
            } else {
                for m in rule.regex.find_iter(text) {
                    raw.push(MatchSpan {
                        start: m.start(),
                        end: m.end(),
                        category: rule.category.clone(),
                    });
                }
            }
        }

        if raw.is_empty() {
            return raw;
        }

        // Deterministic leftmost-longest non-overlapping selection.
        raw.sort_by(|a, b| {
            a.start.cmp(&b.start).then(b.end.cmp(&a.end)).then(a.category.cmp(&b.category))
        });

        let mut chosen = Vec::with_capacity(raw.len());
        let mut cursor = 0usize;
        for span in raw {
            if span.start < cursor {
                continue;
            }
            cursor = span.end;
            chosen.push(span);
        }
        chosen
    }

    /// Redact a plain string in place, preserving display length and incrementing
    /// per-category `counts`.
    pub fn redact_text(&self, text: &str, counts: &mut BTreeMap<String, u64>) -> String {
        let spans = self.find_spans(text);
        if spans.is_empty() {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0usize;
        for span in spans {
            out.push_str(&text[last..span.start]);
            let matched = &text[span.start..span.end];
            let char_width = matched.chars().count();
            out.push_str(&format_fixed_width_replacement(
                &span.category,
                char_width,
                self.config.style,
            ));
            *counts.entry(span.category).or_insert(0) += 1;
            last = span.end;
        }
        out.push_str(&text[last..]);
        out
    }

    /// Redact a decoded [`ScreenGrid`] in place, preserving exact column
    /// alignment and terminal layout while replacing matched spans with
    /// fixed-width redaction cells.
    ///
    /// Also checks multi-line PEM blocks spanning consecutive rows.
    pub fn redact_grid(
        &self,
        grid: &mut ScreenGrid,
        external_pool: Option<&[String]>,
        counts: &mut BTreeMap<String, u64>,
    ) {
        if !self.config.enabled {
            return;
        }
        let rows = usize::from(grid.rows);
        let cols = usize::from(grid.cols);

        // Build full screen text with `\n` between rows and track `(row, col)`
        // for every byte offset so even multi-line PEM blocks are caught!
        let mut full_text = String::with_capacity(rows * (cols + 1));
        // Maps each byte offset in `full_text` to `Some((row, col, cell_width))` or `None` (`\n`).
        let mut byte_to_cell: Vec<Option<(usize, usize, usize)>> =
            Vec::with_capacity(rows * (cols + 1));

        for r in 0..rows {
            let row_base = r * cols;
            for c in 0..cols {
                let cell = grid.cells[row_base + c];
                if cell.attrs & cell_attrs::WIDE_CONTINUATION != 0 {
                    continue;
                }
                let width = if cell.attrs & cell_attrs::WIDE != 0 {
                    2
                } else {
                    1
                };
                match grid.cell_text(cell, external_pool) {
                    CellText::Empty => {
                        full_text.push(' ');
                        byte_to_cell.push(Some((r, c, 1)));
                    }
                    CellText::Char(ch) => {
                        let before = full_text.len();
                        full_text.push(ch);
                        for _ in before..full_text.len() {
                            byte_to_cell.push(Some((r, c, width)));
                        }
                    }
                    CellText::Str(s) => {
                        let before = full_text.len();
                        full_text.push_str(s);
                        for _ in before..full_text.len() {
                            byte_to_cell.push(Some((r, c, width)));
                        }
                    }
                }
            }
            if r + 1 < rows {
                full_text.push('\n');
                byte_to_cell.push(None);
            }
        }

        let spans = self.find_spans(&full_text);
        if spans.is_empty() {
            return;
        }

        for span in spans {
            // Collect affected columns grouped by row.
            let mut row_ranges: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
            for &mapping in &byte_to_cell[span.start..span.end] {
                if let Some((r, c, w)) = mapping {
                    let c_end = (c + w).min(cols);
                    row_ranges
                        .entry(r)
                        .and_modify(|(lo, hi)| {
                            *lo = (*lo).min(c);
                            *hi = (*hi).max(c_end);
                        })
                        .or_insert((c, c_end));
                }
            }

            if row_ranges.is_empty() {
                continue;
            }
            *counts.entry(span.category.clone()).or_insert(0) += 1;

            for (r, (c_start, c_end)) in row_ranges {
                let width = c_end.saturating_sub(c_start);
                if width == 0 {
                    continue;
                }
                let replacement =
                    format_fixed_width_replacement(&span.category, width, self.config.style);
                let row_base = r * cols;
                for (offset, ch) in replacement.chars().take(width).enumerate() {
                    let col = c_start + offset;
                    let orig = grid.cells[row_base + col];
                    grid.cells[row_base + col] = PackedCell {
                        codepoint_or_pool_id: ch as u32,
                        fg_rgba: orig.fg_rgba,
                        bg_rgba: orig.bg_rgba,
                        attrs: orig.attrs & !(cell_attrs::WIDE | cell_attrs::WIDE_CONTINUATION),
                    };
                }
                // If the cell immediately after c_end was a dangling wide continuation, clear it.
                if c_end < cols
                    && (grid.cells[row_base + c_end].attrs & cell_attrs::WIDE_CONTINUATION != 0)
                {
                    grid.cells[row_base + c_end] = PackedCell::EMPTY;
                }
            }
        }
    }

    /// Redact session metadata fields (`events[].label`, `commits[]`, `host` if matched).
    pub fn redact_session_metadata(
        &self,
        session: &mut SessionEntry,
        counts: &mut BTreeMap<String, u64>,
    ) {
        if !self.config.enabled {
            return;
        }
        for ev in &mut session.events {
            ev.label = self.redact_text(&ev.label, counts);
        }
        for commit in &mut session.commits {
            commit.message_summary = self.redact_text(&commit.message_summary, counts);
            commit.branch = self.redact_text(&commit.branch, counts);
        }
    }
}

fn normalize_secret_category(detector: &str) -> String {
    match detector {
        "aws-access-key"
        | "github-token"
        | "github-fine-grained-pat"
        | "anthropic-api-key"
        | "openai-api-key"
        | "google-api-key"
        | "slack-token"
        | "stripe-secret-key" => "api_keys".to_owned(),
        "pem-private-key" => "private_keys".to_owned(),
        "high-entropy" | "assigned-secret" => "secrets".to_owned(),
        other => other.replace('-', "_"),
    }
}

/// Produce a fixed-width string of exactly `width` single-column characters.
pub fn format_fixed_width_replacement(
    category: &str,
    width: usize,
    style: RedactionStyle,
) -> String {
    if width == 0 {
        return String::new();
    }
    match style {
        RedactionStyle::Block => "█".repeat(width),
        RedactionStyle::Tagged => {
            let tag = format!("[REDACTED:{}]", category.to_ascii_uppercase());
            let tag_chars: Vec<char> = tag.chars().collect();
            if tag_chars.len() == width {
                tag
            } else if tag_chars.len() < width {
                let mut out = tag;
                for _ in 0..(width - tag_chars.len()) {
                    out.push('█');
                }
                out
            } else if width >= 4 {
                let mut out: String = tag_chars[..width - 1].iter().collect();
                out.push(']');
                out
            } else {
                "█".repeat(width)
            }
        }
    }
}

/// Detect fleet-wide quiet intervals (dead air) across all sessions' throughput
/// series without modifying any timestamps or terminal bytes.
pub fn detect_dead_air_spans(
    sessions: &[SessionEntry],
    throughput_series: &[ThroughputSeries],
    global_start_ms: u64,
    global_end_ms: u64,
    config: DeadAirConfig,
) -> Vec<DeadAirSpan> {
    if sessions.is_empty() || global_end_ms <= global_start_ms || config.min_duration_ms == 0 {
        return Vec::new();
    }
    let bucket_ms: u64 =
        throughput_series.first().map(|t| u64::from(t.bucket_ms)).unwrap_or(250).max(1);

    let total_buckets = ((global_end_ms - global_start_ms).div_ceil(bucket_ms)) as usize;
    if total_buckets == 0 {
        return Vec::new();
    }

    let mut aggregate_bytes = vec![0u64; total_buckets];
    let mut active_sessions = vec![0u32; total_buckets];

    for (sess, series) in sessions.iter().zip(throughput_series.iter()) {
        // Mark buckets where this session is active.
        if sess.ended_at_ms >= global_start_ms && sess.started_at_ms <= global_end_ms {
            let s_start = sess.started_at_ms.max(global_start_ms);
            let s_end = sess.ended_at_ms.min(global_end_ms);
            let b0 = ((s_start - global_start_ms) / bucket_ms) as usize;
            let b1 = ((s_end - global_start_ms) / bucket_ms) as usize;
            for slot in active_sessions
                .iter_mut()
                .take((b1 + 1).min(total_buckets))
                .skip(b0.min(total_buckets))
            {
                *slot = slot.saturating_add(1);
            }
        }

        // Accumulate bytes into global buckets.
        let s_bms = u64::from(series.bucket_ms);
        for (i, &bytes) in series.buckets.iter().enumerate() {
            if bytes == 0 {
                continue;
            }
            let ts = series.start_ms + (i as u64) * s_bms;
            if ts < global_start_ms || ts >= global_end_ms {
                continue;
            }
            let gi = ((ts - global_start_ms) / bucket_ms) as usize;
            if gi < total_buckets {
                aggregate_bytes[gi] = aggregate_bytes[gi].saturating_add(u64::from(bytes));
            }
        }
    }

    let max_bytes_per_bucket = config.max_aggregate_bytes_per_sec.saturating_mul(bucket_ms) / 1000;

    let mut spans = Vec::new();
    let mut run_start_idx: Option<usize> = None;

    for i in 0..total_buckets {
        let is_quiet = active_sessions[i] > 0 && aggregate_bytes[i] <= max_bytes_per_bucket;
        if is_quiet {
            if run_start_idx.is_none() {
                run_start_idx = Some(i);
            }
        } else if let Some(start_i) = run_start_idx.take() {
            let start_ms = global_start_ms + (start_i as u64) * bucket_ms;
            let end_ms = (global_start_ms + (i as u64) * bucket_ms).min(global_end_ms);
            if end_ms.saturating_sub(start_ms) >= config.min_duration_ms {
                spans.push(DeadAirSpan {
                    start_ms,
                    end_ms,
                    suggested_speed: config.suggested_speed,
                });
            }
        }
    }

    if let Some(start_i) = run_start_idx {
        let start_ms = global_start_ms + (start_i as u64) * bucket_ms;
        let end_ms = global_end_ms;
        if end_ms.saturating_sub(start_ms) >= config.min_duration_ms {
            spans.push(DeadAirSpan {
                start_ms,
                end_ms,
                suggested_speed: config.suggested_speed,
            });
        }
    }

    spans
}

/// Extract deterministic highlight bookmarks from high-signal session events
/// and merge any curated bookmarks supplied in `CurationConfig`.
pub fn extract_bookmarks(sessions: &[SessionEntry], curated: &[Bookmark]) -> Vec<Bookmark> {
    let mut out: Vec<Bookmark> = curated.to_vec();
    let mut seen_ids: BTreeSet<String> = out.iter().map(|b| b.id.clone()).collect();
    let mut category_counters: BTreeMap<&'static str, usize> = BTreeMap::new();

    for sess in sessions {
        let mut saw_test_fail = false;
        for ev in &sess.events {
            let category = match ev.kind {
                SemanticEventKind::AntiHaltingRecovery => Some("anti_halting"),
                SemanticEventKind::InboxDecision => Some("inbox"),
                SemanticEventKind::MilestoneDone => Some("milestone"),
                SemanticEventKind::Error => Some("error"),
                SemanticEventKind::TestFail => {
                    saw_test_fail = true;
                    Some("test_fail")
                }
                SemanticEventKind::TestPass if saw_test_fail => {
                    saw_test_fail = false;
                    Some("test_recovery")
                }
                _ => None,
            };

            if let Some(cat) = category {
                let n = category_counters.entry(cat).or_insert(0);
                *n += 1;
                let id = format!("bm-{cat}-{n}");
                if seen_ids.insert(id.clone()) {
                    out.push(Bookmark {
                        id,
                        ts_ms: ev.ts_ms,
                        session_id: sess.session_id.clone(),
                        title: ev.label.clone(),
                        category: cat.to_owned(),
                    });
                }
            }
        }
    }

    out.sort_by(|a, b| {
        a.ts_ms
            .cmp(&b.ts_ms)
            .then(a.session_id.cmp(&b.session_id))
            .then(a.id.cmp(&b.id))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redactor_preserves_width_and_counts() {
        let redactor = Redactor::new(RedactionConfig {
            hostnames: vec!["prod-db-01.corp.example".into()],
            ..RedactionConfig::default()
        })
        .unwrap();

        let mut counts = BTreeMap::new();
        let line = "key=sk-ant-api03-AAAABBBBCCCCDDDDEEEE1234 ip=10.42.8.15 path=/home/alice/repo";
        let redacted = redactor.redact_text(line, &mut counts);
        assert_eq!(redacted.chars().count(), line.chars().count());
        assert!(!redacted.contains("sk-ant-"));
        assert!(!redacted.contains("10.42.8.15"));
        assert!(!redacted.contains("/home/alice"));
        assert_eq!(counts.get("api_keys").copied().unwrap_or(0), 1);
        assert_eq!(counts.get("private_ips").copied().unwrap_or(0), 1);
        assert_eq!(counts.get("home_paths").copied().unwrap_or(0), 1);
    }
}

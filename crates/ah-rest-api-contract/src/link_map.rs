// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Click-to-open-file source map: link-span types and the shared hit-test
//! algorithm.
//!
//! This module defines the **source map** produced by the executor's eager
//! path resolver (see `specs/Public/Click-To-Open-File.md`) and the
//! self-contained hit-test logic that clients use to answer "is there a link
//! under this cursor position, and what are its targets?".
//!
//! The same source-map format is the shared contract between the Rust hit-test
//! (this module, consumed by the TUI SessionViewer) and the TypeScript hit-test
//! (`webui/shared/src/lib/hit-test.ts`, consumed by the WebUI DOM + xterm.js).
//! A cross-language conformance suite runs identical fixtures through both
//! implementations so they cannot drift.
//!
//! Link spans travel as ordinary [`crate::SessionEvent`]s
//! ([`crate::SessionEvent::LinkSpans`]) persisted as AHR `RecAgentEvent`
//! records — no new frame protocol or sidecar file.

use serde::{Deserialize, Serialize};

/// Serialize a protocol timestamp as decimal text.
///
/// Link-span timestamps may be Unix nanoseconds, which exceed JavaScript's
/// exactly representable integer range. RFC 8259 section 6 only guarantees
/// interoperable integer precision through `2**53 - 1`, so the JSON wire
/// contract uses a decimal string instead:
/// <https://www.rfc-editor.org/rfc/rfc8259#section-6>.
fn serialize_timestamp<S>(value: &u64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&value.to_string())
}

/// Accept the canonical decimal string and the historical JSON-number shape.
///
/// Numeric input remains supported so persisted events and older producers can
/// still be replayed while all newly serialized events preserve nanoseconds.
fn deserialize_timestamp<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum TimestampWire {
        Decimal(String),
        LegacyNumber(u64),
    }

    match TimestampWire::deserialize(deserializer)? {
        TimestampWire::Decimal(value) => value.parse().map_err(serde::de::Error::custom),
        TimestampWire::LegacyNumber(value) => Ok(value),
    }
}

/// Sentinel used for an absent `u32` position (line / column) so the type stays
/// SSZ-encodable (SSZ has no `Option`). Serialised to JSON `null`.
pub const NO_POS: u32 = u32::MAX;

/// [`LinkSpan::kind`] value: a character range within an activity event's text
/// (thoughts, tool output, cards). `start`/`end` are char offsets; `line` and
/// `anchor_byte` are unused (`NO_POS` / `0`).
pub const SPAN_ACTIVITY: u8 = 0;

/// [`LinkSpan::kind`] value: a range on a vt100 terminal grid line. `line` is
/// the absolute vt100 line index, `start`/`end` are column offsets, and
/// `anchor_byte` is the PTY byte offset of the line's first byte (the same
/// correlation `RecSnapshot` uses).
pub const SPAN_TERMINAL: u8 = 1;

fn serialize_utf8<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&String::from_utf8_lossy(bytes))
}

fn deserialize_utf8<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let s = String::deserialize(deserializer)?;
    Ok(s.into_bytes())
}

fn serialize_pos<S>(value: &u32, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if *value == NO_POS {
        serializer.serialize_none()
    } else {
        serializer.serialize_some(value)
    }
}

fn deserialize_pos<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<u32>::deserialize(deserializer)?;
    Ok(opt.unwrap_or(NO_POS))
}

/// One resolved target of a link span.
///
/// A span may carry `0` (never emitted — the text stays inert), `1` (a direct
/// link) or `many` (a disambiguation list) targets.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ssz_derive::Encode, ssz_derive::Decode,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LinkTarget {
    /// Workspace-relative path (POSIX `/` separators), UTF-8.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub path: Vec<u8>,
    /// Whether the target existed at the viewed snapshot.
    pub exists: bool,
    /// Whether the target is a directory.
    pub is_dir: bool,
    /// Whether the file was modified during this session.
    pub modified_in_session: bool,
    /// Optional 1-based line location parsed off a `:line[:col]` suffix
    /// (`NO_POS` when absent; JSON `null`).
    #[serde(serialize_with = "serialize_pos", deserialize_with = "deserialize_pos")]
    pub line: u32,
    /// Optional 1-based column location (`NO_POS` when absent; JSON `null`).
    #[serde(serialize_with = "serialize_pos", deserialize_with = "deserialize_pos")]
    pub col: u32,
}

impl LinkTarget {
    /// Construct a target from a workspace-relative path string.
    pub fn new(path: impl Into<String>, exists: bool) -> Self {
        Self {
            path: path.into().into_bytes(),
            exists,
            is_dir: false,
            modified_in_session: false,
            line: NO_POS,
            col: NO_POS,
        }
    }

    /// The target path as a `String` (lossy).
    pub fn path_str(&self) -> String {
        String::from_utf8_lossy(&self.path).into_owned()
    }

    /// The `:line` location, if any.
    pub fn line_opt(&self) -> Option<u32> {
        (self.line != NO_POS).then_some(self.line)
    }

    /// The `:col` location, if any.
    pub fn col_opt(&self) -> Option<u32> {
        (self.col != NO_POS).then_some(self.col)
    }
}

/// One `(span, targets)` entry of the source map.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ssz_derive::Encode, ssz_derive::Decode,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LinkSpan {
    /// [`SPAN_ACTIVITY`] or [`SPAN_TERMINAL`].
    pub kind: u8,
    /// Inclusive start of the range. Char offset (activity) or column
    /// (terminal).
    pub start: u32,
    /// Exclusive end of the range.
    pub end: u32,
    /// Absolute vt100 line index for [`SPAN_TERMINAL`]; `NO_POS` for activity.
    #[serde(serialize_with = "serialize_pos", deserialize_with = "deserialize_pos")]
    pub line: u32,
    /// PTY byte offset of the anchored line's first byte for terminal spans; `0`
    /// for activity spans.
    pub anchor_byte: u64,
    /// One or more resolved targets (already ranked).
    pub targets: Vec<LinkTarget>,
}

impl LinkSpan {
    /// Build an activity-text span over a char range.
    pub fn activity(start: u32, end: u32, targets: Vec<LinkTarget>) -> Self {
        Self {
            kind: SPAN_ACTIVITY,
            start,
            end,
            line: NO_POS,
            anchor_byte: 0,
            targets,
        }
    }

    /// Build a terminal-grid span over a column range on `line`.
    pub fn terminal(
        line: u32,
        start: u32,
        end: u32,
        anchor_byte: u64,
        targets: Vec<LinkTarget>,
    ) -> Self {
        Self {
            kind: SPAN_TERMINAL,
            start,
            end,
            line,
            anchor_byte,
            targets,
        }
    }

    /// The resolution outcome for this span given its target count.
    pub fn resolution(&self) -> LinkResolution {
        LinkResolution::from_count(self.targets.len())
    }
}

/// Outcome of resolving a token / span: how many targets it carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum LinkResolution {
    /// Zero targets — not a link.
    None,
    /// Exactly one target.
    Unique,
    /// Two or more candidate targets (disambiguation on click).
    Ambiguous,
}

impl LinkResolution {
    /// Classify a target count.
    pub fn from_count(count: usize) -> Self {
        match count {
            0 => LinkResolution::None,
            1 => LinkResolution::Unique,
            _ => LinkResolution::Ambiguous,
        }
    }
}

/// The link-span session event payload.
///
/// Carries a batch of spans that share a `source` (activity text or terminal
/// grid). Persisted as an AHR `RecAgentEvent` (event-kind tag
/// `EVENT_TAG_LINK_SPANS`) and streamed over the existing session-event stream.
#[derive(
    Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ssz_derive::Encode, ssz_derive::Decode,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionLinkSpansEvent {
    /// [`SPAN_ACTIVITY`] or [`SPAN_TERMINAL`] — the source surface these spans
    /// linkify.
    pub source: u8,
    /// The spans (source map entries).
    pub spans: Vec<LinkSpan>,
    /// Unix timestamp (ns), serialized as decimal text to preserve all 64 bits
    /// across JSON/JavaScript boundaries.
    #[serde(
        serialize_with = "serialize_timestamp",
        deserialize_with = "deserialize_timestamp"
    )]
    #[cfg_attr(feature = "utoipa", schema(value_type = String))]
    pub timestamp: u64,
}

/// Request body for the on-demand fallback endpoint
/// `POST /api/v1/sessions/{id}/resolve-path` (for manually selected text).
///
/// The broker forwards this to the executor that owns the workspace; the
/// executor resolves it with the same index behind `list_session_files`
/// (`specs/Public/Click-To-Open-File.md` §Transport).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolvePathRequest {
    /// The manually selected token to resolve.
    pub token: String,
    /// Optional `:line` hint (overrides any suffix on the token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Optional `:col` hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    /// Optional snapshot to scope resolution to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_snapshot: Option<String>,
    /// Optional agent cwd (workspace-relative) to bias ranking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Response body for `POST /api/v1/sessions/{id}/resolve-path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolvePathResponse {
    /// Ranked candidate targets (empty for `none`).
    pub candidates: Vec<LinkTarget>,
    /// The resolution outcome: `none` | `unique` | `ambiguous`.
    pub resolution: LinkResolution,
}

impl ResolvePathResponse {
    /// Build a response from ranked candidates, classifying the resolution.
    pub fn from_candidates(candidates: Vec<LinkTarget>) -> Self {
        let resolution = LinkResolution::from_count(candidates.len());
        Self {
            candidates,
            resolution,
        }
    }
}

/// Map a screen row + scroll offset to an absolute vt100 line index.
///
/// The terminal hit-test works in absolute line coordinates; callers translate
/// a visible click at `screen_row` under a scrollback offset `scroll_top` via
/// this helper so a span found under the cursor is stable across scrolling.
pub fn abs_line(scroll_top: u32, screen_row: u32) -> u32 {
    scroll_top.saturating_add(screen_row)
}

/// Hit-test an **activity-text** cursor position (a char offset) against the
/// source map. Returns the first span whose `[start, end)` range contains
/// `char_pos`.
pub fn hit_test_activity(spans: &[LinkSpan], char_pos: u32) -> Option<&LinkSpan> {
    spans
        .iter()
        .filter(|s| s.kind == SPAN_ACTIVITY)
        .find(|s| char_pos >= s.start && char_pos < s.end)
}

/// Hit-test a **terminal-grid** cursor position (absolute `line` + column
/// `col`) against the source map. Returns the first span on that line whose
/// column range `[start, end)` contains `col`.
pub fn hit_test_terminal(spans: &[LinkSpan], line: u32, col: u32) -> Option<&LinkSpan> {
    spans
        .iter()
        .filter(|s| s.kind == SPAN_TERMINAL && s.line == line)
        .find(|s| col >= s.start && col < s.end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = std::path::PathBuf::from("target/test-logs/ah-rest-api-contract");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    fn log_failure_hint(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    #[test]
    fn resolution_classifies_counts() {
        assert_eq!(LinkResolution::from_count(0), LinkResolution::None);
        assert_eq!(LinkResolution::from_count(1), LinkResolution::Unique);
        assert_eq!(LinkResolution::from_count(3), LinkResolution::Ambiguous);
    }

    #[test]
    fn activity_hit_test_char_range() {
        let spans = vec![LinkSpan::activity(
            4,
            14,
            vec![LinkTarget::new("src/foo.rs", true)],
        )];
        assert!(hit_test_activity(&spans, 3).is_none());
        assert!(hit_test_activity(&spans, 4).is_some());
        assert!(hit_test_activity(&spans, 13).is_some());
        assert!(hit_test_activity(&spans, 14).is_none());
    }

    #[test]
    fn terminal_hit_test_line_and_col() {
        let spans = vec![LinkSpan::terminal(
            2,
            5,
            15,
            40,
            vec![LinkTarget::new("lib/bar.rs", true)],
        )];
        assert!(hit_test_terminal(&spans, 1, 6).is_none());
        assert!(hit_test_terminal(&spans, 2, 4).is_none());
        assert!(hit_test_terminal(&spans, 2, 5).is_some());
        assert!(hit_test_terminal(&spans, 2, 14).is_some());
        assert!(hit_test_terminal(&spans, 2, 15).is_none());
    }

    #[test]
    fn json_roundtrip_uses_null_for_absent_pos() {
        let target = LinkTarget {
            path: b"src/foo.rs".to_vec(),
            exists: true,
            is_dir: false,
            modified_in_session: true,
            line: 3,
            col: NO_POS,
        };
        let json = serde_json::to_value(&target).unwrap();
        assert_eq!(json["path"], "src/foo.rs");
        assert_eq!(json["line"], 3);
        assert!(json["col"].is_null());
        let back: LinkTarget = serde_json::from_value(json).unwrap();
        assert_eq!(back, target);
    }

    #[test]
    fn link_spans_json_preserves_nanoseconds_and_accepts_legacy_numbers() {
        const TIMESTAMP_NS: u64 = 1_784_203_800_000_000_200;
        let event = SessionLinkSpansEvent {
            source: SPAN_ACTIVITY,
            spans: Vec::new(),
            timestamp: TIMESTAMP_NS,
        };
        let json = serde_json::to_value(&event).expect("serialize link-spans event");
        let canonical: SessionLinkSpansEvent =
            serde_json::from_value(json.clone()).expect("deserialize canonical timestamp");
        let legacy: SessionLinkSpansEvent = serde_json::from_value(serde_json::json!({
            "source": SPAN_ACTIVITY,
            "spans": [],
            "timestamp": TIMESTAMP_NS
        }))
        .expect("deserialize legacy numeric timestamp");
        let log_path = write_test_log(
            "link-spans-json-preserves-nanoseconds",
            &format!("serialized={json}\ncanonical={canonical:?}\nlegacy={legacy:?}\n"),
        );
        let hint = log_failure_hint(&log_path);

        assert_eq!(json["timestamp"], TIMESTAMP_NS.to_string(), "{hint}");
        assert_eq!(canonical, event, "{hint}");
        assert_eq!(legacy, event, "{hint}");
    }
}

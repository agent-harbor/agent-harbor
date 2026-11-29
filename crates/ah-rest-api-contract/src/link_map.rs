// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Click-to-open-file source map: link-span types and the shared hit-test
//! algorithm.
//!
//! This module defines the **source map** produced by the recorder's
//! annotation stage (see `specs/Clickable-Identifiers.md`) and the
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

/// [`LinkSpan::anchor_byte`] of a terminal span whose line did not start
/// right after a newline the recorder saw (a row an agent's TUI addressed by
/// cursor, the second row of a wrapped line): no PTY byte maps to it, so a
/// viewer places the span by its `line`.
pub const UNKNOWN_ANCHOR_BYTE: u64 = u64::MAX;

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

fn serialize_optional_timestamp<S>(value: &u64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if *value == NO_EVENT_TIMESTAMP {
        serializer.serialize_none()
    } else {
        serializer.serialize_some(&value.to_string())
    }
}

fn deserialize_optional_timestamp<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum TimestampWire {
        Decimal(String),
        Number(u64),
    }

    match Option::<TimestampWire>::deserialize(deserializer)? {
        None => Ok(NO_EVENT_TIMESTAMP),
        Some(TimestampWire::Decimal(value)) => value.parse().map_err(serde::de::Error::custom),
        Some(TimestampWire::Number(value)) => Ok(value),
    }
}

fn serialize_utf8_list<S>(items: &[Vec<u8>], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeSeq;
    let mut seq = serializer.serialize_seq(Some(items.len()))?;
    for item in items {
        seq.serialize_element(&String::from_utf8_lossy(item))?;
    }
    seq.end()
}

fn deserialize_utf8_list<'de, D>(deserializer: D) -> Result<Vec<Vec<u8>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Vec::<String>::deserialize(deserializer)?
        .into_iter()
        .map(String::into_bytes)
        .collect())
}

/// [`SessionIdentifierSpansEvent::event_timestamp`] of a batch that does not
/// annotate an event's text (a terminal line, a retraction). JSON `null`.
pub const NO_EVENT_TIMESTAMP: u64 = 0;

/// One target of an [`IdentifierSpan`]: what a mark names
/// (`specs/Clickable-Identifiers.md` § "Source-map format").
///
/// It keeps every field of [`LinkTarget`] with the same name and meaning and
/// adds the fields of the other kinds. A field a kind does not use is empty
/// (text), `false` or [`NO_POS`].
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    ssz_derive::Encode,
    ssz_derive::Decode,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct IdentifierTarget {
    /// The target key, `<kind>:<id>`: what a retraction names.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub key: Vec<u8>,
    /// Workspace-relative path: the file, or the file holding a milestone,
    /// issue or requirement definition.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub path: Vec<u8>,
    /// Whether the file existed at the viewed snapshot.
    pub exists: bool,
    /// Whether the file is a directory.
    pub is_dir: bool,
    /// Whether the file was modified during this session.
    pub modified_in_session: bool,
    /// 1-based line: the cited `:line`, or the line of a definition
    /// (`NO_POS` when absent; JSON `null`).
    #[serde(serialize_with = "serialize_pos", deserialize_with = "deserialize_pos")]
    pub line: u32,
    /// 1-based cited column (`NO_POS` when absent; JSON `null`).
    #[serde(serialize_with = "serialize_pos", deserialize_with = "deserialize_pos")]
    pub col: u32,
    /// A milestone, issue or requirement identifier.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub id: Vec<u8>,
    /// A commit's full object name (lowercase hex).
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub commit: Vec<u8>,
    /// The repository a commit belongs to (its workspace-relative path; empty
    /// for the session's own repository at the workspace root).
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub repo: Vec<u8>,
    /// A session's canonical id.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub session_id: Vec<u8>,
    /// A session's display handle.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub handle: Vec<u8>,
    /// A session's short id.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub short_id: Vec<u8>,
    /// A URL's text.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub url: Vec<u8>,
}

impl IdentifierTarget {
    /// The file fields as a [`LinkTarget`], for the `LinkSpans` batch the
    /// stage writes beside an `IdentifierSpans` batch with file marks.
    pub fn to_link_target(&self) -> LinkTarget {
        LinkTarget {
            path: self.path.clone(),
            exists: self.exists,
            is_dir: self.is_dir,
            modified_in_session: self.modified_in_session,
            line: self.line,
            col: self.col,
        }
    }

    /// The target key as text (lossy).
    pub fn key_str(&self) -> String {
        String::from_utf8_lossy(&self.key).into_owned()
    }
}

/// One mark of an `IdentifierSpans` batch.
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    ssz_derive::Encode,
    ssz_derive::Decode,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct IdentifierSpan {
    /// The batch's source ([`SPAN_ACTIVITY`] or [`SPAN_TERMINAL`]).
    pub kind: u8,
    /// First character (Unicode scalar value) of the mark: in the event's
    /// text, or in the batch's `line_text`.
    pub start: u32,
    /// One past its last character.
    pub end: u32,
    /// The identifier kind: `file`, `milestone`, `issue`, `requirement`,
    /// `commit`, `session` or `url`.
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub id_kind: Vec<u8>,
    /// What the mark names, ranked: one is a direct link, several a choice.
    pub targets: Vec<IdentifierTarget>,
}

impl IdentifierSpan {
    /// The identifier kind as text (lossy).
    pub fn id_kind_str(&self) -> String {
        String::from_utf8_lossy(&self.id_kind).into_owned()
    }
}

/// The identifier-spans session event payload: the annotation stage's marks
/// of one terminal line or one event's text, and the targets it retracts
/// (`specs/Clickable-Identifiers.md` § "Source-map format").
///
/// It keeps every field of [`SessionLinkSpansEvent`] with the same name and
/// meaning. A grid batch's spans count characters of `line_text`, and a
/// viewer places them on every displayed logical line whose text equals it;
/// an event-text batch adds its spans to the event whose `timestamp` is
/// `event_timestamp`. A batch that only retracts carries no spans, no line
/// text and no event timestamp, and applies to the marks of both sources.
/// Persisted as an AHR `RecAgentEvent` under its own event-kind tag.
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    ssz_derive::Encode,
    ssz_derive::Decode,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SessionIdentifierSpansEvent {
    /// [`SPAN_ACTIVITY`] (event text) or [`SPAN_TERMINAL`] (grid).
    pub source: u8,
    /// The marks.
    pub spans: Vec<IdentifierSpan>,
    /// Unix timestamp (ns), serialized as decimal text; the `LinkSpans`
    /// batch written beside this one carries the same value.
    #[serde(
        serialize_with = "serialize_timestamp",
        deserialize_with = "deserialize_timestamp"
    )]
    #[cfg_attr(feature = "utoipa", schema(value_type = String))]
    pub timestamp: u64,
    /// Grid: the logical line's text, which every span of the batch is on.
    /// Event text of a `Log` event: the annotated text, which the spans count
    /// characters of (its event's millisecond timestamp can be shared).
    #[serde(
        serialize_with = "serialize_utf8",
        deserialize_with = "deserialize_utf8"
    )]
    pub line_text: Vec<u8>,
    /// Event text: the `timestamp` of the event the spans annotate, as that
    /// event carries it ([`NO_EVENT_TIMESTAMP`], JSON `null`, otherwise).
    #[serde(
        serialize_with = "serialize_optional_timestamp",
        deserialize_with = "deserialize_optional_timestamp"
    )]
    #[cfg_attr(feature = "utoipa", schema(value_type = Option<String>))]
    pub event_timestamp: u64,
    /// Target keys the batch retracts: every viewer drops these targets from
    /// the marks it shows, and a mark left with no target.
    #[serde(
        serialize_with = "serialize_utf8_list",
        deserialize_with = "deserialize_utf8_list"
    )]
    #[cfg_attr(feature = "utoipa", schema(value_type = Vec<String>))]
    pub retracted: Vec<Vec<u8>>,
}

impl SessionIdentifierSpansEvent {
    /// The batch's line text (lossy).
    pub fn line_text_str(&self) -> String {
        String::from_utf8_lossy(&self.line_text).into_owned()
    }
}

/// The marks a reader that knows both variants shows for a stream of
/// session events: every `IdentifierSpans` batch, and each `LinkSpans` batch
/// that no `IdentifierSpans` batch of the same `timestamp` supersedes (a
/// recording made before the annotation stage, or a stream from an earlier
/// pin's executor). The stage writes a batch with file marks as `LinkSpans`
/// and then `IdentifierSpans` with one timestamp, so each mark is counted once
/// (`specs/Clickable-Identifiers.md` § "Source-map format").
pub fn batches_to_show<'a>(
    events: impl IntoIterator<Item = &'a crate::SessionEvent> + Clone,
) -> (
    Vec<&'a SessionLinkSpansEvent>,
    Vec<&'a SessionIdentifierSpansEvent>,
) {
    let superseded: std::collections::HashSet<u64> = events
        .clone()
        .into_iter()
        .filter_map(|event| match event {
            crate::SessionEvent::IdentifierSpans(batch) => Some(batch.timestamp),
            _ => None,
        })
        .collect();
    let mut links = Vec::new();
    let mut identifiers = Vec::new();
    for event in events {
        match event {
            crate::SessionEvent::LinkSpans(batch) if !superseded.contains(&batch.timestamp) => {
                links.push(batch);
            }
            crate::SessionEvent::IdentifierSpans(batch) => identifiers.push(batch),
            _ => {}
        }
    }
    (links, identifiers)
}

/// The text field of a session event that the annotation stage annotates (a
/// thought's text, a log's or an error's message, a tool result's output),
/// or `None` for an event without one. An event-text `IdentifierSpans` batch
/// counts characters of this text of the event its `event_timestamp` names
/// (`specs/Clickable-Identifiers.md` § "The annotation stage"), so the stage
/// and every viewer that places such a batch read the text here.
pub fn annotated_event_text(event: &crate::SessionEvent) -> Option<String> {
    let lossy = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    match event {
        crate::SessionEvent::Thought(e) => Some(lossy(&e.thought)),
        crate::SessionEvent::Log(e) => Some(lossy(&e.message)),
        crate::SessionEvent::Error(e) => Some(lossy(&e.message)),
        crate::SessionEvent::ToolResult(e) => Some(lossy(&e.tool_output)),
        _ => None,
    }
}

/// Request body for the on-demand fallback endpoint
/// `POST /api/v1/sessions/{id}/resolve-path` (for manually selected text).
///
/// The broker forwards this to the executor that owns the workspace; the
/// executor looks the token up in the registry its annotation stage uses
/// (`specs/Clickable-Identifiers.md` § "Transport").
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

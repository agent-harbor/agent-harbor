// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Versioned `replay-manifest.json` (v1) schema, `fleet-sessions.json` sidecar
//! metadata schema, and Far-LOD throughput series (`AHTP` v1) binary codec.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §4.3.

use std::collections::BTreeMap;
use std::io::{self, Cursor, Read, Write};

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use serde::{Deserialize, Serialize};

/// Current `replay-manifest.json` schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Magic bytes for Far-LOD throughput series binary files (`AHTP` v1).
pub const THROUGHPUT_MAGIC: [u8; 4] = *b"AHTP";

/// Version of the `AHTP` throughput binary series format.
pub const THROUGHPUT_VERSION: u16 = 1;

/// Default Far-LOD throughput bucket width in milliseconds (250 ms).
pub const DEFAULT_THROUGHPUT_BUCKET_MS: u16 = 250;

/// Root manifest describing a multi-session infinite-canvas replay bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayManifest {
    pub schema_version: u32,
    pub bundle_id: String,
    pub title: String,
    pub created_at: String,
    pub time_range: TimeRange,
    pub container: ContainerMeta,
    pub redaction: RedactionReport,
    pub hosts: Vec<HostEntry>,
    pub milestones: Vec<MilestoneEntry>,
    pub dead_air_spans: Vec<DeadAirSpan>,
    pub bookmarks: Vec<Bookmark>,
    pub sessions: Vec<SessionEntry>,
}

/// Global synchronized time span of the replay bundle (Unix epoch ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRange {
    pub start_ms: u64,
    pub end_ms: u64,
    pub duration_ms: u64,
}

/// Container packaging mode for a replay bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerMode {
    Directory,
    SingleFile,
}

/// Compression codec applied to `AHCF` frame chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressionKind {
    Zstd,
    Gzip,
    None,
}

/// Container packaging metadata recorded in `replay-manifest.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerMeta {
    pub mode: ContainerMode,
    pub compression: CompressionKind,
    pub chunk_duration_ms: u64,
}

/// Audit report for the deterministic redaction pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionReport {
    pub applied: bool,
    pub rules_sha256: String,
    pub counts: BTreeMap<String, u64>,
}

/// Participating fleet host metadata and applied clock-skew correction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    pub id: String,
    pub label: String,
    pub clock_skew_ms: i64,
}

/// Milestone band / cluster metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneEntry {
    pub id: String,
    pub title: String,
    pub color: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Advisory fleet-wide quiet interval for non-destructive dead-air compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadAirSpan {
    pub start_ms: u64,
    pub end_ms: u64,
    pub suggested_speed: u32,
}

/// Highlight bookmark pointing to a pivotal moment in the replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: String,
    pub ts_ms: u64,
    pub session_id: String,
    pub title: String,
    pub category: String,
}

/// Agent hierarchy role in a fleet campaign.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    Manager,
    Coord,
    #[default]
    Impl,
    Review,
    Supervisor,
}

/// Terminal exit status of a recorded session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitStatus {
    #[default]
    Completed,
    Failed,
    Cancelled,
    Running,
}

/// Provenance reference to a session's source `.ahr` recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAhrMeta {
    pub filename: String,
    pub sha256: String,
    pub download_url: Option<String>,
}

/// Attributed Git commit landed by a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitEntry {
    pub sha: String,
    pub short_sha: String,
    pub branch: String,
    pub message_summary: String,
    pub ts_ms: u64,
}

/// Semantic event marker kind extracted from AHR event records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticEventKind {
    InboxDecision,
    AntiHaltingRecovery,
    OverloadHold,
    TestPass,
    TestFail,
    Commit,
    Snapshot,
    Error,
    MilestoneDone,
}

/// Visual/semantic severity for an extracted event marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSeverity {
    Info,
    Success,
    Warning,
    Error,
}

/// Time-ordered semantic marker anchored to a session timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticEvent {
    pub ts_ms: u64,
    pub kind: SemanticEventKind,
    pub label: String,
    pub severity: EventSeverity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_byte: Option<u64>,
}

/// Reference to a session's Far-LOD throughput binary series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThroughputSeriesRef {
    pub bucket_ms: u16,
    pub chunk_ref: String,
}

/// Descriptor for one indexed binary `AHCF` v1 frame chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameChunkRef {
    pub chunk_id: String,
    pub path: String,
    pub container_offset: u64,
    pub container_length: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub keyframe_count: u32,
    pub sha256: String,
}

/// Manifest entry describing a single indexed agent session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEntry {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    pub host: String,
    pub agent: String,
    pub role: SessionRole,
    pub milestone: String,
    pub repo: String,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub raw_started_at_ms: u64,
    pub raw_ended_at_ms: u64,
    pub initial_cols: u16,
    pub initial_rows: u16,
    pub exit_status: ExitStatus,
    pub source_ahr: SourceAhrMeta,
    pub commits: Vec<CommitEntry>,
    pub events: Vec<SemanticEvent>,
    pub throughput_series: ThroughputSeriesRef,
    pub frame_chunks: Vec<FrameChunkRef>,
}

/// Optional `fleet-sessions.json` sidecar file supplying fleet metadata
/// enrichment when fields are absent from `.ahr` records.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetSessionsSidecar {
    #[serde(default)]
    pub bundle_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostSidecarMeta>,
    #[serde(default)]
    pub milestones: BTreeMap<String, MilestoneSidecarMeta>,
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionSidecarMeta>,
}

/// Optional per-host label and clock-skew metadata in `fleet-sessions.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSidecarMeta {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub clock_skew_ms: Option<i64>,
}

/// Optional milestone metadata in `fleet-sessions.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneSidecarMeta {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

/// Optional per-session metadata enrichment in `fleet-sessions.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSidecarMeta {
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub role: Option<SessionRole>,
    #[serde(default)]
    pub milestone: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub initial_cols: Option<u16>,
    #[serde(default)]
    pub initial_rows: Option<u16>,
    #[serde(default)]
    pub exit_status: Option<ExitStatus>,
    #[serde(default)]
    pub download_url: Option<String>,
    #[serde(default)]
    pub spawned_at_raw_ms: Option<u64>,
    #[serde(default)]
    pub commits: Vec<CommitEntry>,
}

/// Far-LOD PTY byte-throughput time series (`AHTP` v1).
///
/// Each bucket `i` holds the total raw PTY bytes written in the interval
/// `[start_ms + i * bucket_ms, start_ms + (i + 1) * bucket_ms)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThroughputSeries {
    pub bucket_ms: u16,
    pub start_ms: u64,
    pub buckets: Vec<u32>,
}

impl ThroughputSeries {
    /// Construct an empty throughput series starting at `start_ms`.
    pub fn new(start_ms: u64, bucket_ms: u16, bucket_count: usize) -> Self {
        Self {
            bucket_ms: bucket_ms.max(1),
            start_ms,
            buckets: vec![0u32; bucket_count],
        }
    }

    /// Record `byte_count` PTY bytes arriving at `ts_ms`.
    pub fn record(&mut self, ts_ms: u64, byte_count: usize) {
        if ts_ms < self.start_ms {
            return;
        }
        let idx = ((ts_ms - self.start_ms) / u64::from(self.bucket_ms)) as usize;
        if idx >= self.buckets.len() {
            self.buckets.resize(idx + 1, 0);
        }
        self.buckets[idx] =
            self.buckets[idx].saturating_add(byte_count.min(u32::MAX as usize) as u32);
    }

    /// Return instantaneous throughput in bytes/second at `ts_ms` (`O(1)`).
    pub fn bytes_per_sec_at(&self, ts_ms: u64) -> f64 {
        if ts_ms < self.start_ms || self.buckets.is_empty() {
            return 0.0;
        }
        let idx = ((ts_ms - self.start_ms) / u64::from(self.bucket_ms)) as usize;
        let bytes = self.buckets.get(idx).copied().unwrap_or(0);
        f64::from(bytes) * 1000.0 / f64::from(self.bucket_ms)
    }

    /// Encode to the compact little-endian `AHTP` v1 binary layout.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(20 + self.buckets.len() * 4);
        out.extend_from_slice(&THROUGHPUT_MAGIC);
        out.write_u16::<LittleEndian>(THROUGHPUT_VERSION).unwrap();
        out.write_u16::<LittleEndian>(self.bucket_ms).unwrap();
        out.write_u64::<LittleEndian>(self.start_ms).unwrap();
        out.write_u32::<LittleEndian>(self.buckets.len() as u32).unwrap();
        for &count in &self.buckets {
            out.write_u32::<LittleEndian>(count).unwrap();
        }
        out
    }

    /// Decode from the `AHTP` v1 binary layout.
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 20 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated AHTP header",
            ));
        }
        let mut cur = Cursor::new(bytes);
        let mut magic = [0u8; 4];
        cur.read_exact(&mut magic)?;
        if magic != THROUGHPUT_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid AHTP magic: {magic:02x?}"),
            ));
        }
        let version = cur.read_u16::<LittleEndian>()?;
        if version != THROUGHPUT_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported AHTP version: {version}"),
            ));
        }
        let bucket_ms = cur.read_u16::<LittleEndian>()?;
        if bucket_ms == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "AHTP bucket_ms must be non-zero",
            ));
        }
        let start_ms = cur.read_u64::<LittleEndian>()?;
        let count = cur.read_u32::<LittleEndian>()? as usize;
        let expected_len = 20usize
            .checked_add(count.saturating_mul(4))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "AHTP count overflow"))?;
        if bytes.len() < expected_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "truncated AHTP payload: expected {expected_len} bytes, got {}",
                    bytes.len()
                ),
            ));
        }
        let mut buckets = Vec::with_capacity(count);
        for _ in 0..count {
            buckets.push(cur.read_u32::<LittleEndian>()?);
        }
        Ok(Self {
            bucket_ms,
            start_ms,
            buckets,
        })
    }
}

/// Deterministic palette colors for milestones when no color is specified.
pub fn default_milestone_color(index: usize) -> &'static str {
    const PALETTE: &[&str] = &[
        "#3B82F6", // cobalt
        "#10B981", // emerald
        "#8B5CF6", // violet
        "#F59E0B", // amber
        "#EC4899", // pink
        "#06B6D4", // cyan
        "#F97316", // orange
        "#14B8A6", // teal
    ];
    PALETTE[index % PALETTE.len()]
}

/// Helper to write canonical pretty JSON bytes deterministically.
pub fn serialize_manifest_json(manifest: &ReplayManifest) -> serde_json::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(4096);
    serde_json::to_writer_pretty(&mut buf, manifest)?;
    let _ = buf.write_all(b"\n");
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throughput_series_roundtrip_and_rate() {
        let mut ts = ThroughputSeries::new(1_000, 250, 0);
        ts.record(1_000, 100);
        ts.record(1_120, 150);
        ts.record(1_500, 500);
        let bytes = ts.encode();
        let decoded = ThroughputSeries::decode(&bytes).unwrap();
        assert_eq!(decoded, ts);
        assert_eq!(decoded.buckets, vec![250, 0, 500]);
        assert!((decoded.bytes_per_sec_at(1_100) - 1000.0).abs() < 1e-6);
        assert!((decoded.bytes_per_sec_at(1_550) - 2000.0).abs() < 1e-6);
        assert_eq!(decoded.bytes_per_sec_at(999), 0.0);
        assert_eq!(decoded.bytes_per_sec_at(9_999), 0.0);
    }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// File format definitions for .ahr (Agent Harbor Recording) files
//
// See: specs/ah-agent-record.md for complete specification
// Format: Sequence of independent Brotli-compressed blocks with timestamped PTY records

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use std::io::{self, Read, Write};

/// Magic bytes for AHR block header: 'AHRC' = 0x43524841
pub const AHR_MAGIC: u32 = 0x43524841;

/// Current AHR format version
pub const AHR_VERSION: u16 = 1;

/// Size of the block header in bytes
pub const BLOCK_HEADER_SIZE: usize = 48;

/// Record type tags
pub const REC_DATA: u8 = 0;
pub const REC_RESIZE: u8 = 1;
pub const REC_INPUT: u8 = 2;
pub const REC_MARK: u8 = 3;
pub const REC_SNAPSHOT: u8 = 4;
pub const REC_AGENT_EVENT: u8 = 5;
/// AgentHarborFS snapshot manifest payload record.
///
/// Carries the JSON representation of `AgentHarborFsManifestResponse` from the
/// REST sync protocol. This stable tag intentionally matches the section kind
/// allocated by `specs/AgentHarborFS/Cross-Machine-Branch-Sharing.md`.
pub const REC_SNAPSHOT_MANIFEST: u8 = 0x10;
/// AgentHarborFS CAS blob payload record.
///
/// The record header carries algorithm/hash and payload-size metadata; the
/// body carries either compressed or raw blob bytes depending on the
/// `compressed` flag.
pub const REC_SNAPSHOT_BLOB: u8 = 0x11;
/// Snapshot blob index record mapping hash to AHR record location.
pub const REC_SNAPSHOT_INDEX: u8 = 0x12;

/// Event kind tag constants for RecAgentEvent.
/// Maps to ObservedEventKind discriminants for quick filtering without JSON deserialization.
pub const EVENT_TAG_TOOL_EXECUTION: u8 = 0;
pub const EVENT_TAG_FILE_MODIFICATION: u8 = 1;
pub const EVENT_TAG_TERMINAL_COMMAND: u8 = 2;
pub const EVENT_TAG_AGENT_MESSAGE: u8 = 3;
pub const EVENT_TAG_USER_MESSAGE: u8 = 4;
pub const EVENT_TAG_SESSION_INFO: u8 = 5;
pub const EVENT_TAG_SUB_AGENT_START: u8 = 6;
pub const EVENT_TAG_SUB_AGENT_END: u8 = 7;
/// Click-to-open-file link spans (source map). Payload is a JSON-encoded
/// `SessionEvent::LinkSpans`. See `specs/Clickable-Identifiers.md`.
pub const EVENT_TAG_LINK_SPANS: u8 = 8;
/// Clickable-identifier spans (the annotation stage's marks of every kind, and
/// its retractions). Payload is a JSON-encoded `SessionEvent::IdentifierSpans`.
/// A tag of its own, because readers of [`EVENT_TAG_LINK_SPANS`] decode that
/// tag's payload as `LinkSpans` (`specs/Clickable-Identifiers.md` §
/// "Source-map format").
pub const EVENT_TAG_IDENTIFIER_SPANS: u8 = 9;

/// The event kind tag of a `SessionEvent` payload.
///
/// Every writer of `SessionEvent` payloads into an AHR file uses this one
/// mapping, so the readers that filter on the tag before decoding (the REST
/// server's session-info visitor, for one) see the same tag whichever writer
/// produced the record: the server's live event writer, or `ah session
/// import` (`specs/Fleet-Session-Archive.md` §3 "Upload format").
pub fn session_event_kind_tag(event: &ah_rest_api_contract::SessionEvent) -> u8 {
    use ah_rest_api_contract::SessionEvent;
    match event {
        SessionEvent::Thought(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::ToolUse(_) => EVENT_TAG_TOOL_EXECUTION,
        SessionEvent::ToolResult(_) => EVENT_TAG_TOOL_EXECUTION,
        SessionEvent::FileEdit(_) => EVENT_TAG_FILE_MODIFICATION,
        SessionEvent::FileRead(_) => EVENT_TAG_FILE_MODIFICATION,
        SessionEvent::UserInput(_) => EVENT_TAG_USER_MESSAGE,
        SessionEvent::Status(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::Log(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::Error(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::Diff(_) => EVENT_TAG_FILE_MODIFICATION,
        SessionEvent::Plan(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::TurnComplete(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::Workspace(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::SubAgent(_) => EVENT_TAG_SUB_AGENT_START,
        SessionEvent::Delegation(_) => EVENT_TAG_SUB_AGENT_START,
        SessionEvent::Orchestration(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::LlmRequest(_) => EVENT_TAG_AGENT_MESSAGE,
        // Written beside the `LlmRequest` it accounts for, with the same tag.
        SessionEvent::LlmUsage(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::ContextFiles(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::FleetFence(_) | SessionEvent::FleetHost(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::SessionStarted(_)
        | SessionEvent::SessionAwaitingInput(_)
        | SessionEvent::SessionResumed(_)
        | SessionEvent::SessionEnded(_)
        | SessionEvent::ProxyCredentialRotated(_)
        | SessionEvent::ProxyRateLimitAbsorbed(_)
        | SessionEvent::SpendWarning(_)
        | SessionEvent::BudgetCircuitBreakerTripped(_)
        | SessionEvent::BudgetOverrideApproved(_)
        | SessionEvent::BudgetConstraintExpired(_)
        | SessionEvent::DispatcherRestarted(_)
        | SessionEvent::AntiHaltingResumeConfirmed(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::AgentQuestion(_)
        | SessionEvent::Participant(_)
        | SessionEvent::ContextInjection(_)
        | SessionEvent::LoginRequired(_)
        | SessionEvent::ApprovalRequired(_)
        | SessionEvent::SessionWaitingForRateLimitReset(_)
        | SessionEvent::SessionRateLimitWaitCompleted(_)
        | SessionEvent::SessionAccountSwitched(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::LinkSpans(_) => EVENT_TAG_LINK_SPANS,
        SessionEvent::IdentifierSpans(_) => EVENT_TAG_IDENTIFIER_SPANS,
        SessionEvent::PriorityChanged(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::LlmTraffic(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::LlmTrafficCapReached(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::ProxySilence(_) => EVENT_TAG_SESSION_INFO,
        // HD-AREQ6: a held overload sequence and the recorder's
        // overload-resume episodes.
        SessionEvent::ProxyOverloadHold(_) | SessionEvent::OverloadResume(_) => {
            EVENT_TAG_SESSION_INFO
        }
        SessionEvent::InvestigationVerdict(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::SessionActivityObservation(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::SessionAwaitingInputKind(_) => EVENT_TAG_SESSION_INFO,
        // The refinements of an absorbed hold and of a resume (Session-Analytics
        // M7 D2), tagged like the events they refine.
        SessionEvent::ProxyRateLimitAbsorbedReason(_) | SessionEvent::SessionResumedKind(_) => {
            EVENT_TAG_SESSION_INFO
        }
        // Badge attribution facts (`specs/Public-Telemetry-Badges.md`).
        SessionEvent::SessionGitCommitAttributed(_)
        | SessionEvent::SessionPullRequestAttributed(_)
        | SessionEvent::SessionRepoInventorySample(_)
        | SessionEvent::SessionGitCommitPatchId(_)
        | SessionEvent::SessionGitCommitMessageDigest(_)
        | SessionEvent::SessionPullRequestMergeObserved(_)
        | SessionEvent::SessionPullRequestBaseBranch(_)
        | SessionEvent::SessionDeepResearchCompleted(_)
        | SessionEvent::AgentCacheReport(_)
        | SessionEvent::AgentSessionReport(_)
        | SessionEvent::LlmUsageTiming(_)
        // The derived prevented-halts level (PHM-AREQ1). It is published on a
        // session's channel and never written to an AHR, so no writer reaches
        // this arm; it is tagged as session info for the sake of a reader that
        // is handed one anyway.
        | SessionEvent::PreventedHalts(_)
        | SessionEvent::RunnerReport(_)
        // The session's account handoff (FM2 Spec Changes record 20).
        | SessionEvent::SessionAccountHandoff(_) => EVENT_TAG_SESSION_INFO,
        // A command handed to a person and its return (ICH1 D0,
        // `specs/Agent-Anti-Halting.md` § "Handing a command to a person"):
        // session lifecycle facts, recorded by the live recorder.
        SessionEvent::CommandHandedToPerson(_) | SessionEvent::CommandReturned(_) => {
            EVENT_TAG_SESSION_INFO
        }
        // A supervision record (Agent Session Supervision §10.1): a session
        // lifecycle fact.
        SessionEvent::SessionSupervision(_) => EVENT_TAG_SESSION_INFO,
    }
}

/// Block header (48 bytes, little-endian)
/// Describes a single Brotli-compressed block of records
#[derive(Debug, Clone, PartialEq)]
pub struct AhrBlockHeader {
    /// Magic bytes: 'AHRC' = 0x43524841
    pub magic: u32,
    /// Format version (currently 1)
    pub version: u16,
    /// Size of this header structure in bytes
    pub header_len: u16,
    /// Wall clock timestamp (ns) of the first record in this block
    pub start_ts_ns: u64,
    /// PTY byte offset immediately BEFORE the first DATA record
    pub start_byte_off: u64,
    /// Bytes of the Records Segment before compression
    pub uncompressed_len: u32,
    /// Bytes of the Brotli payload that follows this header
    pub compressed_len: u32,
    /// Number of records in the segment
    pub record_count: u32,
    /// Flags: bit 0 = is_last_block (best-effort)
    pub flags: u8,
    /// Reserved for future use (must be zero)
    pub reserved: [u8; 7],
}

impl AhrBlockHeader {
    /// Create a new block header with default values
    pub fn new(start_ts_ns: u64, start_byte_off: u64) -> Self {
        Self {
            magic: AHR_MAGIC,
            version: AHR_VERSION,
            header_len: BLOCK_HEADER_SIZE as u16,
            start_ts_ns,
            start_byte_off,
            uncompressed_len: 0,
            compressed_len: 0,
            record_count: 0,
            flags: 0,
            reserved: [0; 7],
        }
    }

    /// Mark this as the last block in the stream
    pub fn set_last_block(&mut self, is_last: bool) {
        if is_last {
            self.flags |= 0x01;
        } else {
            self.flags &= !0x01;
        }
    }

    /// Check if this is marked as the last block
    pub fn is_last_block(&self) -> bool {
        self.flags & 0x01 != 0
    }

    /// Write the header to a writer
    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        w.write_u32::<LittleEndian>(self.magic)?;
        w.write_u16::<LittleEndian>(self.version)?;
        w.write_u16::<LittleEndian>(self.header_len)?;
        w.write_u64::<LittleEndian>(self.start_ts_ns)?;
        w.write_u64::<LittleEndian>(self.start_byte_off)?;
        w.write_u32::<LittleEndian>(self.uncompressed_len)?;
        w.write_u32::<LittleEndian>(self.compressed_len)?;
        w.write_u32::<LittleEndian>(self.record_count)?;
        w.write_u8(self.flags)?;
        w.write_all(&self.reserved)?;
        Ok(())
    }

    /// Read a header from a reader
    pub fn read_from<R: Read>(mut r: R) -> io::Result<Self> {
        let magic = r.read_u32::<LittleEndian>()?;
        if magic != AHR_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Invalid AHR magic: expected 0x{:08X}, got 0x{:08X}",
                    AHR_MAGIC, magic
                ),
            ));
        }

        let version = r.read_u16::<LittleEndian>()?;
        if version > AHR_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Unsupported AHR version: {} (max supported: {})",
                    version, AHR_VERSION
                ),
            ));
        }

        let header_len = r.read_u16::<LittleEndian>()?;
        let start_ts_ns = r.read_u64::<LittleEndian>()?;
        let start_byte_off = r.read_u64::<LittleEndian>()?;
        let uncompressed_len = r.read_u32::<LittleEndian>()?;
        let compressed_len = r.read_u32::<LittleEndian>()?;
        let record_count = r.read_u32::<LittleEndian>()?;
        let flags = r.read_u8()?;
        let mut reserved = [0u8; 7];
        r.read_exact(&mut reserved)?;

        Ok(Self {
            magic,
            version,
            header_len,
            start_ts_ns,
            start_byte_off,
            uncompressed_len,
            compressed_len,
            record_count,
            flags,
            reserved,
        })
    }
}

/// Common record header (12 bytes)
#[derive(Debug, Clone, PartialEq)]
pub struct RecHeader {
    /// Record type tag (REC_DATA, REC_RESIZE, REC_INPUT, REC_MARK)
    pub tag: u8,
    /// Padding for alignment (must be zero)
    pub pad: [u8; 3],
    /// Event timestamp (CLOCK_REALTIME in nanoseconds)
    pub ts_ns: u64,
}

impl RecHeader {
    pub fn new(tag: u8, ts_ns: u64) -> Self {
        Self {
            tag,
            pad: [0; 3],
            ts_ns,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        w.write_u8(self.tag)?;
        w.write_all(&self.pad)?;
        w.write_u64::<LittleEndian>(self.ts_ns)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R) -> io::Result<Self> {
        let tag = r.read_u8()?;
        let mut pad = [0u8; 3];
        r.read_exact(&mut pad)?;
        let ts_ns = r.read_u64::<LittleEndian>()?;
        Ok(Self { tag, pad, ts_ns })
    }
}

/// PTY output data record
#[derive(Debug, Clone, PartialEq)]
pub struct RecData {
    pub header: RecHeader,
    /// Byte offset for the FIRST byte of payload in the global PTY stream
    pub start_byte_off: u64,
    /// Payload length in bytes
    pub len: u32,
    /// Raw PTY bytes
    pub bytes: Vec<u8>,
}

impl RecData {
    pub fn new(ts_ns: u64, start_byte_off: u64, bytes: Vec<u8>) -> Self {
        Self {
            header: RecHeader::new(REC_DATA, ts_ns),
            start_byte_off,
            len: bytes.len() as u32,
            bytes,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u64::<LittleEndian>(self.start_byte_off)?;
        w.write_u32::<LittleEndian>(self.len)?;
        w.write_all(&self.bytes)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let start_byte_off = r.read_u64::<LittleEndian>()?;
        let len = r.read_u32::<LittleEndian>()?;
        let mut bytes = vec![0u8; len as usize];
        r.read_exact(&mut bytes)?;
        Ok(Self {
            header,
            start_byte_off,
            len,
            bytes,
        })
    }
}

/// Terminal resize record
#[derive(Debug, Clone, PartialEq)]
pub struct RecResize {
    pub header: RecHeader,
    /// Terminal columns after resize
    pub cols: u16,
    /// Terminal rows after resize
    pub rows: u16,
}

impl RecResize {
    pub fn new(ts_ns: u64, cols: u16, rows: u16) -> Self {
        Self {
            header: RecHeader::new(REC_RESIZE, ts_ns),
            cols,
            rows,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u16::<LittleEndian>(self.cols)?;
        w.write_u16::<LittleEndian>(self.rows)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let cols = r.read_u16::<LittleEndian>()?;
        let rows = r.read_u16::<LittleEndian>()?;
        Ok(Self { header, cols, rows })
    }
}

/// Input keystroke record (optional)
#[derive(Debug, Clone, PartialEq)]
pub struct RecInput {
    pub header: RecHeader,
    /// Input length in bytes
    pub len: u32,
    /// Raw input bytes (may be redacted)
    pub bytes: Vec<u8>,
}

impl RecInput {
    pub fn new(ts_ns: u64, bytes: Vec<u8>) -> Self {
        Self {
            header: RecHeader::new(REC_INPUT, ts_ns),
            len: bytes.len() as u32,
            bytes,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u32::<LittleEndian>(self.len)?;
        w.write_all(&self.bytes)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let len = r.read_u32::<LittleEndian>()?;
        let mut bytes = vec![0u8; len as usize];
        r.read_exact(&mut bytes)?;
        Ok(Self { header, len, bytes })
    }
}

/// Internal marker record (reserved for future use)
#[derive(Debug, Clone, PartialEq)]
pub struct RecMark {
    pub header: RecHeader,
    /// Semantic sub-type code
    pub code: u32,
    /// Optional value
    pub val: u32,
}

impl RecMark {
    pub fn new(ts_ns: u64, code: u32, val: u32) -> Self {
        Self {
            header: RecHeader::new(REC_MARK, ts_ns),
            code,
            val,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u32::<LittleEndian>(self.code)?;
        w.write_u32::<LittleEndian>(self.val)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let code = r.read_u32::<LittleEndian>()?;
        let val = r.read_u32::<LittleEndian>()?;
        Ok(Self { header, code, val })
    }
}

/// Sentinel value indicating no expected event is associated with this snapshot.
///
/// Used in the binary format to represent `Option::None` for the expected_event_idx field.
pub const SNAPSHOT_NO_EXPECTED_EVENT: u32 = 0xFFFFFFFF;

/// Filesystem snapshot record
///
/// Written when `ah agent fs snapshot` notifies the recorder of a new snapshot.
/// Links the snapshot ID to a specific PTY byte offset for time-travel integration.
///
/// # Event Association Fields
///
/// The `expected_event_idx` and `observed_event_idx` fields enable correlation between
/// snapshots and tool executions:
///
/// - `expected_event_idx`: Index into ExpectedEventTimeline (planned tool calls).
///   Use `SNAPSHOT_NO_EXPECTED_EVENT` (0xFFFFFFFF) when not associated with a planned event.
///
/// - `observed_event_idx`: Index into ObservedEventTimeline (actual tool executions).
///   Every snapshot should have an observed event index since snapshots are only taken
///   when actual execution occurs.
///
/// # Backward Compatibility
///
/// When reading older AHR files that don't contain event indices, both fields will be
/// set to their default values (SNAPSHOT_NO_EXPECTED_EVENT and 0 respectively).
#[derive(Debug, Clone, PartialEq)]
pub struct RecSnapshot {
    pub header: RecHeader,
    /// ID of the filesystem snapshot that was created
    pub snapshot_id: u64,
    /// PTY byte offset at snapshot time (for anchoring)
    pub anchor_byte: u64,
    /// Index into ExpectedEventTimeline, or SNAPSHOT_NO_EXPECTED_EVENT if not applicable
    pub expected_event_idx: u32,
    /// Index into ObservedEventTimeline
    pub observed_event_idx: u32,
    /// Optional UTF-8 label for the snapshot
    pub label: String,
}

impl RecSnapshot {
    /// Create a new snapshot record with event association.
    ///
    /// # Arguments
    ///
    /// * `ts_ns` - Timestamp in nanoseconds since UNIX epoch
    /// * `snapshot_id` - Unique identifier for the filesystem snapshot
    /// * `anchor_byte` - PTY byte offset at snapshot time
    /// * `expected_event_idx` - Index into ExpectedEventTimeline, or None
    /// * `observed_event_idx` - Index into ObservedEventTimeline
    /// * `label` - Human-readable label for the snapshot
    pub fn new(
        ts_ns: u64,
        snapshot_id: u64,
        anchor_byte: u64,
        expected_event_idx: Option<u32>,
        observed_event_idx: u32,
        label: String,
    ) -> Self {
        Self {
            header: RecHeader::new(REC_SNAPSHOT, ts_ns),
            snapshot_id,
            anchor_byte,
            expected_event_idx: expected_event_idx.unwrap_or(SNAPSHOT_NO_EXPECTED_EVENT),
            observed_event_idx,
            label,
        }
    }

    /// Create a snapshot record without event indices (for backward compatibility).
    ///
    /// This creates a snapshot with no expected event and observed_event_idx = 0.
    pub fn new_without_events(
        ts_ns: u64,
        snapshot_id: u64,
        anchor_byte: u64,
        label: String,
    ) -> Self {
        Self::new(ts_ns, snapshot_id, anchor_byte, None, 0, label)
    }

    /// Get the expected event index as an Option.
    ///
    /// Returns None if the raw value is SNAPSHOT_NO_EXPECTED_EVENT.
    pub fn expected_event_index(&self) -> Option<u32> {
        if self.expected_event_idx == SNAPSHOT_NO_EXPECTED_EVENT {
            None
        } else {
            Some(self.expected_event_idx)
        }
    }

    /// Check if this snapshot has an associated expected event.
    pub fn has_expected_event(&self) -> bool {
        self.expected_event_idx != SNAPSHOT_NO_EXPECTED_EVENT
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u64::<LittleEndian>(self.snapshot_id)?;
        w.write_u64::<LittleEndian>(self.anchor_byte)?;
        w.write_u32::<LittleEndian>(self.expected_event_idx)?;
        w.write_u32::<LittleEndian>(self.observed_event_idx)?;

        // Write label length and bytes
        let label_bytes = self.label.as_bytes();
        w.write_u16::<LittleEndian>(label_bytes.len() as u16)?;
        w.write_all(label_bytes)?;

        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let snapshot_id = r.read_u64::<LittleEndian>()?;
        let anchor_byte = r.read_u64::<LittleEndian>()?;
        let expected_event_idx = r.read_u32::<LittleEndian>()?;
        let observed_event_idx = r.read_u32::<LittleEndian>()?;

        // Read label
        let label_len = r.read_u16::<LittleEndian>()? as usize;
        let mut label_bytes = vec![0u8; label_len];
        r.read_exact(&mut label_bytes)?;
        let label = String::from_utf8(label_bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid UTF-8 in snapshot label: {}", e),
            )
        })?;

        Ok(Self {
            header,
            snapshot_id,
            anchor_byte,
            expected_event_idx,
            observed_event_idx,
            label,
        })
    }
}

/// Agent event record — captures observed events in AHR files.
///
/// Stores the event kind as a JSON-encoded payload, making the format
/// extensible to new event types without binary format changes.
/// Used for: thinking blocks, LLM requests, sub-agent boundaries,
/// user messages, session metadata, tool executions, etc.
#[derive(Debug, Clone, PartialEq)]
pub struct RecAgentEvent {
    pub header: RecHeader,
    /// ObservedEvent index in the timeline
    pub event_idx: u32,
    /// Event kind tag (for quick filtering without deserializing JSON).
    /// Maps to ObservedEventKind discriminant — see EVENT_TAG_* constants.
    pub event_kind_tag: u8,
    /// JSON-encoded event data (the ObservedEventKind payload)
    pub payload: Vec<u8>,
}

/// AgentHarborFS manifest payload embedded in an AHR file.
#[derive(Debug, Clone, PartialEq)]
pub struct RecSnapshotManifest {
    pub header: RecHeader,
    pub len: u32,
    pub json: Vec<u8>,
}

impl RecSnapshotManifest {
    pub fn new(ts_ns: u64, json: Vec<u8>) -> Self {
        Self {
            header: RecHeader::new(REC_SNAPSHOT_MANIFEST, ts_ns),
            len: json.len() as u32,
            json,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u32::<LittleEndian>(self.len)?;
        w.write_all(&self.json)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let len = r.read_u32::<LittleEndian>()?;
        let mut json = vec![0u8; len as usize];
        r.read_exact(&mut json)?;
        Ok(Self { header, len, json })
    }
}

/// One AgentHarborFS CAS blob embedded in an AHR file.
#[derive(Debug, Clone, PartialEq)]
pub struct RecSnapshotBlob {
    pub header: RecHeader,
    pub algorithm: String,
    pub hash: String,
    pub compressed: bool,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub bytes: Vec<u8>,
}

impl RecSnapshotBlob {
    pub fn new(
        ts_ns: u64,
        algorithm: String,
        hash: String,
        compressed: bool,
        compressed_size: u64,
        uncompressed_size: u64,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            header: RecHeader::new(REC_SNAPSHOT_BLOB, ts_ns),
            algorithm,
            hash,
            compressed,
            compressed_size,
            uncompressed_size,
            bytes,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        let algorithm = self.algorithm.as_bytes();
        let hash = self.hash.as_bytes();
        if algorithm.len() > u8::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snapshot blob algorithm is too long",
            ));
        }
        if hash.len() > u16::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snapshot blob hash is too long",
            ));
        }
        w.write_u8(algorithm.len() as u8)?;
        w.write_u16::<LittleEndian>(hash.len() as u16)?;
        w.write_u8(u8::from(self.compressed))?;
        w.write_u64::<LittleEndian>(self.compressed_size)?;
        w.write_u64::<LittleEndian>(self.uncompressed_size)?;
        w.write_all(algorithm)?;
        w.write_all(hash)?;
        w.write_all(&self.bytes)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let algorithm_len = r.read_u8()? as usize;
        let hash_len = r.read_u16::<LittleEndian>()? as usize;
        let compressed = match r.read_u8()? {
            0 => false,
            1 => true,
            value => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid snapshot blob compressed flag: {value}"),
                ));
            }
        };
        let compressed_size = r.read_u64::<LittleEndian>()?;
        let uncompressed_size = r.read_u64::<LittleEndian>()?;
        let mut algorithm_bytes = vec![0u8; algorithm_len];
        r.read_exact(&mut algorithm_bytes)?;
        let mut hash_bytes = vec![0u8; hash_len];
        r.read_exact(&mut hash_bytes)?;
        let mut bytes = vec![0u8; compressed_size as usize];
        r.read_exact(&mut bytes)?;
        let algorithm = String::from_utf8(algorithm_bytes).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid UTF-8 in snapshot blob algorithm: {err}"),
            )
        })?;
        let hash = String::from_utf8(hash_bytes).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid UTF-8 in snapshot blob hash: {err}"),
            )
        })?;
        Ok(Self {
            header,
            algorithm,
            hash,
            compressed,
            compressed_size,
            uncompressed_size,
            bytes,
        })
    }
}

/// A lookup entry for one carried snapshot blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotIndexEntry {
    pub hash: String,
    pub block_offset: u64,
    pub record_index: u32,
}

/// Index mapping blob hashes to approximate AHR record locations.
#[derive(Debug, Clone, PartialEq)]
pub struct RecSnapshotIndex {
    pub header: RecHeader,
    pub entries: Vec<SnapshotIndexEntry>,
}

impl RecSnapshotIndex {
    pub fn new(ts_ns: u64, entries: Vec<SnapshotIndexEntry>) -> Self {
        Self {
            header: RecHeader::new(REC_SNAPSHOT_INDEX, ts_ns),
            entries,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u32::<LittleEndian>(self.entries.len() as u32)?;
        for entry in &self.entries {
            let hash = entry.hash.as_bytes();
            if hash.len() > u16::MAX as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "snapshot index hash is too long",
                ));
            }
            w.write_u16::<LittleEndian>(hash.len() as u16)?;
            w.write_u64::<LittleEndian>(entry.block_offset)?;
            w.write_u32::<LittleEndian>(entry.record_index)?;
            w.write_all(hash)?;
        }
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let count = r.read_u32::<LittleEndian>()? as usize;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let hash_len = r.read_u16::<LittleEndian>()? as usize;
            let block_offset = r.read_u64::<LittleEndian>()?;
            let record_index = r.read_u32::<LittleEndian>()?;
            let mut hash_bytes = vec![0u8; hash_len];
            r.read_exact(&mut hash_bytes)?;
            let hash = String::from_utf8(hash_bytes).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid UTF-8 in snapshot index hash: {err}"),
                )
            })?;
            entries.push(SnapshotIndexEntry {
                hash,
                block_offset,
                record_index,
            });
        }
        Ok(Self { header, entries })
    }
}

impl RecAgentEvent {
    pub fn new(ts_ns: u64, event_idx: u32, event_kind_tag: u8, payload: Vec<u8>) -> Self {
        Self {
            header: RecHeader::new(REC_AGENT_EVENT, ts_ns),
            event_idx,
            event_kind_tag,
            payload,
        }
    }

    pub fn write_to<W: Write>(&self, mut w: W) -> io::Result<()> {
        self.header.write_to(&mut w)?;
        w.write_u32::<LittleEndian>(self.event_idx)?;
        w.write_u8(self.event_kind_tag)?;
        w.write_u32::<LittleEndian>(self.payload.len() as u32)?;
        w.write_all(&self.payload)?;
        Ok(())
    }

    pub fn read_from<R: Read>(mut r: R, header: RecHeader) -> io::Result<Self> {
        let event_idx = r.read_u32::<LittleEndian>()?;
        let event_kind_tag = r.read_u8()?;
        let payload_len = r.read_u32::<LittleEndian>()? as usize;
        let mut payload = vec![0u8; payload_len];
        r.read_exact(&mut payload)?;
        Ok(Self {
            header,
            event_idx,
            event_kind_tag,
            payload,
        })
    }
}

/// Unified record type for all record kinds
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    Data(RecData),
    Resize(RecResize),
    Input(RecInput),
    Mark(RecMark),
    Snapshot(RecSnapshot),
    AgentEvent(RecAgentEvent),
    SnapshotManifest(RecSnapshotManifest),
    SnapshotBlob(RecSnapshotBlob),
    SnapshotIndex(RecSnapshotIndex),
}

impl Record {
    /// Get the timestamp of this record
    pub fn ts_ns(&self) -> u64 {
        match self {
            Record::Data(r) => r.header.ts_ns,
            Record::Resize(r) => r.header.ts_ns,
            Record::Input(r) => r.header.ts_ns,
            Record::Mark(r) => r.header.ts_ns,
            Record::Snapshot(r) => r.header.ts_ns,
            Record::AgentEvent(r) => r.header.ts_ns,
            Record::SnapshotManifest(r) => r.header.ts_ns,
            Record::SnapshotBlob(r) => r.header.ts_ns,
            Record::SnapshotIndex(r) => r.header.ts_ns,
        }
    }

    /// Write the record to a writer
    pub fn write_to<W: Write>(&self, w: W) -> io::Result<()> {
        match self {
            Record::Data(r) => r.write_to(w),
            Record::Resize(r) => r.write_to(w),
            Record::Input(r) => r.write_to(w),
            Record::Mark(r) => r.write_to(w),
            Record::Snapshot(r) => r.write_to(w),
            Record::AgentEvent(r) => r.write_to(w),
            Record::SnapshotManifest(r) => r.write_to(w),
            Record::SnapshotBlob(r) => r.write_to(w),
            Record::SnapshotIndex(r) => r.write_to(w),
        }
    }

    /// Parse a record from raw bytes, returning the record and bytes consumed
    pub fn parse_from_bytes(data: &[u8]) -> io::Result<(Self, usize)> {
        let mut cursor = std::io::Cursor::new(data);
        let start_pos = cursor.position() as usize;

        let header = RecHeader::read_from(&mut cursor)?;
        let record = match header.tag {
            REC_DATA => Record::Data(RecData::read_from(&mut cursor, header)?),
            REC_RESIZE => Record::Resize(RecResize::read_from(&mut cursor, header)?),
            REC_INPUT => Record::Input(RecInput::read_from(&mut cursor, header)?),
            REC_MARK => Record::Mark(RecMark::read_from(&mut cursor, header)?),
            REC_SNAPSHOT => Record::Snapshot(RecSnapshot::read_from(&mut cursor, header)?),
            REC_AGENT_EVENT => Record::AgentEvent(RecAgentEvent::read_from(&mut cursor, header)?),
            REC_SNAPSHOT_MANIFEST => {
                Record::SnapshotManifest(RecSnapshotManifest::read_from(&mut cursor, header)?)
            }
            REC_SNAPSHOT_BLOB => {
                Record::SnapshotBlob(RecSnapshotBlob::read_from(&mut cursor, header)?)
            }
            REC_SNAPSHOT_INDEX => {
                Record::SnapshotIndex(RecSnapshotIndex::read_from(&mut cursor, header)?)
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Unknown record tag: {}", header.tag),
                ));
            }
        };

        let consumed = cursor.position() as usize - start_pos;
        Ok((record, consumed))
    }

    /// Read a record from a reader (requires reading the header first)
    pub fn read_from<R: Read>(mut r: R) -> io::Result<Self> {
        let header = RecHeader::read_from(&mut r)?;
        match header.tag {
            REC_DATA => Ok(Record::Data(RecData::read_from(r, header)?)),
            REC_RESIZE => Ok(Record::Resize(RecResize::read_from(r, header)?)),
            REC_INPUT => Ok(Record::Input(RecInput::read_from(r, header)?)),
            REC_MARK => Ok(Record::Mark(RecMark::read_from(r, header)?)),
            REC_SNAPSHOT => Ok(Record::Snapshot(RecSnapshot::read_from(r, header)?)),
            REC_AGENT_EVENT => Ok(Record::AgentEvent(RecAgentEvent::read_from(r, header)?)),
            REC_SNAPSHOT_MANIFEST => Ok(Record::SnapshotManifest(RecSnapshotManifest::read_from(
                r, header,
            )?)),
            REC_SNAPSHOT_BLOB => Ok(Record::SnapshotBlob(RecSnapshotBlob::read_from(r, header)?)),
            REC_SNAPSHOT_INDEX => Ok(Record::SnapshotIndex(RecSnapshotIndex::read_from(
                r, header,
            )?)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unknown record tag: {}", header.tag),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Verifies AhrBlockHeader serialization and deserialization preserves all fields.
    #[test]
    fn test_block_header_roundtrip() {
        let mut header = AhrBlockHeader::new(1234567890, 5000);
        header.uncompressed_len = 1024;
        header.compressed_len = 512;
        header.record_count = 10;
        header.set_last_block(true);

        let mut buf = Vec::new();
        header.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let decoded = AhrBlockHeader::read_from(&mut cursor).unwrap();

        assert_eq!(header, decoded);
        assert!(decoded.is_last_block());
    }

    /// Verifies RecData serialization and deserialization preserves payload bytes.
    #[test]
    fn test_rec_data_roundtrip() {
        let data = RecData::new(9876543210, 1000, b"hello world".to_vec());

        let mut buf = Vec::new();
        data.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        let decoded = RecData::read_from(&mut cursor, header).unwrap();

        assert_eq!(data, decoded);
        assert_eq!(decoded.bytes, b"hello world");
    }

    /// Verifies RecResize serialization and deserialization preserves dimensions.
    #[test]
    fn test_rec_resize_roundtrip() {
        let resize = RecResize::new(1111111111, 120, 40);

        let mut buf = Vec::new();
        resize.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        let decoded = RecResize::read_from(&mut cursor, header).unwrap();

        assert_eq!(resize, decoded);
        assert_eq!(decoded.cols, 120);
        assert_eq!(decoded.rows, 40);
    }

    /// Verifies RecSnapshot serialization and deserialization preserves id, anchor, and label.
    #[test]
    fn test_rec_snapshot_roundtrip() {
        let snapshot = RecSnapshot::new(
            1234567890,
            42,
            1000,
            Some(5),
            10,
            "checkpoint-after-build".to_string(),
        );

        let mut buf = Vec::new();
        snapshot.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        let decoded = RecSnapshot::read_from(&mut cursor, header).unwrap();

        assert_eq!(snapshot, decoded);
        assert_eq!(decoded.snapshot_id, 42);
        assert_eq!(decoded.anchor_byte, 1000);
        assert_eq!(decoded.expected_event_idx, 5);
        assert_eq!(decoded.observed_event_idx, 10);
        assert_eq!(decoded.label, "checkpoint-after-build");
        assert!(decoded.has_expected_event());
        assert_eq!(decoded.expected_event_index(), Some(5));
    }

    /// Verifies RecSnapshot handles empty label strings correctly.
    #[test]
    fn test_rec_snapshot_empty_label() {
        let snapshot = RecSnapshot::new_without_events(1111111111, 99, 5000, String::new());

        let mut buf = Vec::new();
        snapshot.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        let decoded = RecSnapshot::read_from(&mut cursor, header).unwrap();

        assert_eq!(snapshot, decoded);
        assert_eq!(decoded.label, "");
        assert!(!decoded.has_expected_event());
        assert_eq!(decoded.expected_event_index(), None);
    }

    /// Verifies RecSnapshot with no expected event uses sentinel value correctly.
    #[test]
    fn test_rec_snapshot_no_expected_event() {
        let snapshot = RecSnapshot::new(
            2222222222,
            77,
            3000,
            None, // No expected event
            15,
            "manual-snapshot".to_string(),
        );

        let mut buf = Vec::new();
        snapshot.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        let decoded = RecSnapshot::read_from(&mut cursor, header).unwrap();

        assert_eq!(snapshot, decoded);
        assert_eq!(decoded.expected_event_idx, SNAPSHOT_NO_EXPECTED_EVENT);
        assert_eq!(decoded.observed_event_idx, 15);
        assert!(!decoded.has_expected_event());
        assert_eq!(decoded.expected_event_index(), None);
    }

    /// Verifies RecAgentEvent serialization and deserialization preserves all fields.
    #[test]
    fn test_rec_agent_event_roundtrip() {
        let payload = br#"{"tool":"bash","command":"ls -la"}"#.to_vec();
        let event = RecAgentEvent::new(5555555555, 42, EVENT_TAG_TOOL_EXECUTION, payload.clone());

        let mut buf = Vec::new();
        event.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        assert_eq!(header.tag, REC_AGENT_EVENT);
        let decoded = RecAgentEvent::read_from(&mut cursor, header).unwrap();

        assert_eq!(event, decoded);
        assert_eq!(decoded.event_idx, 42);
        assert_eq!(decoded.event_kind_tag, EVENT_TAG_TOOL_EXECUTION);
        assert_eq!(decoded.payload, payload);
    }

    #[test]
    fn test_snapshot_manifest_record_roundtrip() {
        let record = RecSnapshotManifest::new(123, br#"{"version":1}"#.to_vec());
        let mut buf = Vec::new();
        record.write_to(&mut buf).unwrap();
        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        assert_eq!(header.tag, REC_SNAPSHOT_MANIFEST);
        let decoded = RecSnapshotManifest::read_from(&mut cursor, header).unwrap();
        assert_eq!(decoded, record);
    }

    #[test]
    fn test_snapshot_blob_record_roundtrip() {
        let record = RecSnapshotBlob::new(
            124,
            "b3".to_string(),
            "abc123".to_string(),
            false,
            5,
            5,
            b"hello".to_vec(),
        );
        let mut buf = Vec::new();
        record.write_to(&mut buf).unwrap();
        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        assert_eq!(header.tag, REC_SNAPSHOT_BLOB);
        let decoded = RecSnapshotBlob::read_from(&mut cursor, header).unwrap();
        assert_eq!(decoded, record);
    }

    #[test]
    fn test_snapshot_index_record_roundtrip() {
        let record = RecSnapshotIndex::new(
            125,
            vec![SnapshotIndexEntry {
                hash: "abc123".to_string(),
                block_offset: 48,
                record_index: 7,
            }],
        );
        let mut buf = Vec::new();
        record.write_to(&mut buf).unwrap();
        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        assert_eq!(header.tag, REC_SNAPSHOT_INDEX);
        let decoded = RecSnapshotIndex::read_from(&mut cursor, header).unwrap();
        assert_eq!(decoded, record);
    }

    /// Verifies RecAgentEvent works with an empty payload.
    #[test]
    fn test_rec_agent_event_empty_payload() {
        let event = RecAgentEvent::new(6666666666, 0, EVENT_TAG_SESSION_INFO, Vec::new());

        let mut buf = Vec::new();
        event.write_to(&mut buf).unwrap();

        let mut cursor = Cursor::new(buf);
        let header = RecHeader::read_from(&mut cursor).unwrap();
        let decoded = RecAgentEvent::read_from(&mut cursor, header).unwrap();

        assert_eq!(event, decoded);
        assert!(decoded.payload.is_empty());
    }

    /// Verifies RecAgentEvent with sub-agent event tags.
    #[test]
    fn test_rec_agent_event_sub_agent_tags() {
        let start_payload = br#"{"agent_id":"sub-1","model":"claude-opus"}"#.to_vec();
        let start = RecAgentEvent::new(
            7000000000,
            10,
            EVENT_TAG_SUB_AGENT_START,
            start_payload.clone(),
        );

        let end_payload = br#"{"agent_id":"sub-1","exit_code":0}"#.to_vec();
        let end = RecAgentEvent::new(8000000000, 11, EVENT_TAG_SUB_AGENT_END, end_payload.clone());

        for event in [start, end] {
            let mut buf = Vec::new();
            event.write_to(&mut buf).unwrap();

            let mut cursor = Cursor::new(buf);
            let header = RecHeader::read_from(&mut cursor).unwrap();
            let decoded = RecAgentEvent::read_from(&mut cursor, header).unwrap();
            assert_eq!(event, decoded);
        }
    }

    /// Verifies all Record variants serialize and deserialize correctly.
    #[test]
    fn test_record_enum_roundtrip() {
        let records = vec![
            Record::Data(RecData::new(100, 0, b"test".to_vec())),
            Record::Resize(RecResize::new(200, 80, 24)),
            Record::Input(RecInput::new(300, b"abc".to_vec())),
            Record::Mark(RecMark::new(400, 1, 2)),
            Record::Snapshot(RecSnapshot::new(
                500,
                1,
                2000,
                Some(3),
                7,
                "test-snapshot".to_string(),
            )),
            Record::AgentEvent(RecAgentEvent::new(
                600,
                99,
                EVENT_TAG_AGENT_MESSAGE,
                br#"{"text":"thinking..."}"#.to_vec(),
            )),
        ];

        for record in records {
            let mut buf = Vec::new();
            record.write_to(&mut buf).unwrap();

            let mut cursor = Cursor::new(buf);
            let decoded = Record::read_from(&mut cursor).unwrap();

            assert_eq!(record, decoded);
        }
    }

    /// Verifies Record::parse_from_bytes works for AgentEvent.
    #[test]
    fn test_record_parse_from_bytes_agent_event() {
        let record = Record::AgentEvent(RecAgentEvent::new(
            12345,
            7,
            EVENT_TAG_USER_MESSAGE,
            br#"{"content":"hello"}"#.to_vec(),
        ));

        let mut buf = Vec::new();
        record.write_to(&mut buf).unwrap();

        let (decoded, consumed) = Record::parse_from_bytes(&buf).unwrap();
        assert_eq!(record, decoded);
        assert_eq!(consumed, buf.len());
    }
}

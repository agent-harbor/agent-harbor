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
/// `SessionEvent::LinkSpans`. See `specs/Click-To-Open-File.md`.
pub const EVENT_TAG_LINK_SPANS: u8 = 8;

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

/// The most bytes any one length of an AHR stream may state (1 GiB): a
/// block's `compressed_len` and `uncompressed_len`, a record's payload, a
/// snapshot blob's `compressed_size` and `uncompressed_size`.
///
/// Every length an AHR stream states comes from the stream, which can come
/// from anywhere: an executor's upload, a snapshot import. A reader refuses a
/// larger length with [`AhrLengthError::OverLimit`] before it allocates
/// anything for it, and holds no length below it on trust either: memory for a
/// read follows the bytes that arrive ([`read_stated`]), and memory for a
/// decoded payload follows the bytes the decoder produces, stopping one byte
/// past what the stream states ([`decompress_stated`]).
///
/// The writer cuts its blocks at 256 KiB of records (`WriterConfig`), so a
/// block is that plus at most one record. Its largest records are the agent
/// events and frames the REST server accepts (a 64 MiB request body at most)
/// and snapshot blobs, each a whole file in a block of its own: only a
/// snapshot of a file over 1 GiB states more than this.
pub const MAX_STATED_LEN: u64 = 1 << 30;

/// The most bytes of records a writer puts in one block (1 GiB less 1 MiB):
/// [`MAX_STATED_LEN`] less room for Brotli's worst-case expansion of input it
/// cannot compress (a few bytes per 16 KiB), so the block's `compressed_len`
/// is within the limit too. A record larger than this is refused by the
/// writer (specs/ah-agent-record.md §5.1.4).
pub const MAX_BLOCK_RECORDS_LEN: u64 = MAX_STATED_LEN - (1 << 20);

/// The most bytes one AgentHarborFS snapshot-payload reading (a snapshot
/// export or import) decodes in total, across all its blocks, the records
/// parsed from them and its compressed blobs (8 GiB), unless the reader is
/// given another budget or [`PAYLOAD_DECODE_BUDGET_ENV`] sets one
/// (specs/ah-agent-record.md §5.1.4). See [`DecodeBudget`].
///
/// `AhrSnapshotPayloadReader::read_payload` keeps every blob it decodes, and
/// it reads files other hosts send (a snapshot import), so each length within
/// [`MAX_STATED_LEN`] would otherwise add up to as many gigabytes as a file of
/// a few KiB per Brotli bomb states. A writer of snapshot payloads refuses a
/// payload over the same budget (`SnapshotPayloadWriter`).
///
/// This budget is the snapshot payload's own, apart from the recording
/// readers' ([`DEFAULT_RECORDING_DECODE_BUDGET`]), and higher: a workspace
/// snapshot is one payload that is read whole, and each byte of a block is
/// charged twice ([`BLOCK_DECODE_COPIES`]), so 8 GiB lets an export or import
/// carry about 4 GiB of snapshot data, eight times what the recording floor
/// would let it carry.
pub const DEFAULT_PAYLOAD_DECODE_BUDGET: u64 = 8 << 30;

/// The least a recording reader (`AhrReader`) may decode in all, across every
/// reading it makes (1 GiB), unless [`RECORDING_DECODE_BUDGET_ENV`] sets
/// another (specs/ah-agent-record.md §5.1.4). See [`DecodeBudget::recording`].
///
/// A recording reader keeps what it reads ([`crate::AhrReader::read_all_events`]
/// and [`crate::AhrReader::read_all_records`] return every record), and some
/// readers read recordings other hosts send. 1 GiB is the most one block may
/// state ([`MAX_STATED_LEN`]): a reader can always decode one block of a
/// recording, but a crafted header that states that much is charged twice
/// ([`BLOCK_DECODE_COPIES`]) and refused before it is decoded.
pub const DEFAULT_RECORDING_DECODE_BUDGET: u64 = 1 << 30;

/// How many bytes a recording reader may decode for each compressed byte it
/// has read, above [`DEFAULT_RECORDING_DECODE_BUDGET`].
///
/// Honest recordings run to many gigabytes of compressed blocks (terminal
/// output and agent events compress far less than 64 to 1, and each decoded
/// byte is charged twice), so a fixed total would refuse them. A Brotli bomb
/// states thousands of decoded bytes per compressed byte; held to 128, a file
/// makes its reader decode at most 1 GiB plus 128 times its own length.
pub const RECORDING_DECODE_RATIO: u64 = 128;

/// The environment variable that sets the floor of the recording readers' decode
/// budget, as a decimal byte count, in place of
/// [`DEFAULT_RECORDING_DECODE_BUDGET`]. A reader given a budget in code keeps it.
pub const RECORDING_DECODE_BUDGET_ENV: &str = "AH_AHR_RECORDING_DECODE_BUDGET";

/// How many times the decoded length of a block is charged to a decode budget:
/// once for the decoded Records Segment, and once for the records parsed from
/// it, which copy its bytes while the segment is still held.
pub const BLOCK_DECODE_COPIES: u64 = 2;

/// The environment variable that sets the decode budget of the snapshot
/// payload readers and writers a process creates (AgentHarborFS snapshot
/// export and import), as a decimal byte count, in place of
/// [`DEFAULT_PAYLOAD_DECODE_BUDGET`]. One given a budget in code keeps it.
pub const PAYLOAD_DECODE_BUDGET_ENV: &str = "AH_AHR_PAYLOAD_DECODE_BUDGET";

/// The most columns a `RESIZE` record may state (specs/ah-agent-record.md
/// §5.1.4).
pub const MAX_TERMINAL_COLS: u16 = 4096;

/// The most rows a `RESIZE` record may state.
pub const MAX_TERMINAL_ROWS: u16 = 1024;

/// The most cells (columns times rows) a `RESIZE` record may state: 1 Mi, a
/// grid of 1024 x 1024. Replay sizes its terminal grid from these (vt100
/// keeps 32 bytes a cell, in a main and an alternate grid), so they bound the
/// grid at 64 MiB whatever the stream states. They do not bound the
/// scrollback replay keeps, which costs a row of the width for each line it
/// holds (specs/ah-agent-record.md §5.1.4).
pub const MAX_TERMINAL_CELLS: u32 = 1 << 20;

/// The bytes a record header takes on the wire: its tag, padding and
/// timestamp. No record is shorter, so a block holds at most its length
/// divided by this many records.
pub const REC_HEADER_WIRE_LEN: usize = 12;

/// The bytes a `SNAPSHOT_INDEX` entry takes before its hash: the hash's
/// length, the block offset and the record index.
const SNAPSHOT_INDEX_ENTRY_MIN_LEN: usize = 2 + 8 + 4;

/// How much a read of a stated length reserves before its bytes arrive
/// (1 MiB): a whole block at the writer's default size, so the usual block
/// and record cost one allocation, while a length the input does not back
/// costs at most this much.
const FIRST_RESERVE: usize = 1 << 20;

/// How many items a list a stream counts reserves before they parse. The
/// list grows as items actually arrive, each of which takes input.
pub(crate) const FIRST_ITEMS: usize = 1024;

/// A length, count or terminal size an AHR stream states that a reader
/// refused, before allocating anything for it (specs/ah-agent-record.md
/// §5.1.4).
///
/// Readers return it inside an [`io::Error`] (see [`AhrLengthError::of`]), so
/// every caller keeps its `io::Result` and the error kinds it handles:
///
/// - [`io::ErrorKind::UnexpectedEof`] for [`Self::PastInput`] and
///   [`Self::CountPastInput`]: the input ends before the length does, which is
///   what a stream cut short looks like, so a reader that stops at a torn tail
///   still stops there;
/// - [`io::ErrorKind::OutOfMemory`] for [`Self::AllocationFailed`];
/// - [`io::ErrorKind::InvalidData`] for the rest: the stream is malformed.
///
/// A server that reads a stream it was sent answers every variant but
/// [`Self::AllocationFailed`] as the client's fault (4xx).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AhrLengthError {
    /// The length is over [`MAX_STATED_LEN`].
    #[error("AHR {field} states {stated} bytes, over the {limit}-byte limit")]
    OverLimit {
        /// The length field, as `<record or block> <field>`.
        field: &'static str,
        /// The length the stream states.
        stated: u64,
        /// The most it may state.
        limit: u64,
    },
    /// The input ends before the bytes the length states.
    #[error("AHR {field} states {stated} bytes, but the input ends after {available}")]
    PastInput {
        field: &'static str,
        stated: u64,
        /// The bytes the input held.
        available: u64,
    },
    /// The input ends before the items a count states.
    #[error("AHR {field} states {stated} entries, but the input ends after {found}")]
    CountPastInput {
        field: &'static str,
        stated: u64,
        /// The entries the input held.
        found: u64,
    },
    /// A compressed payload decodes to more bytes than its length states.
    #[error("AHR {field}: decompressed size mismatch: states {stated} bytes, decodes to more")]
    DecodesPastStated { field: &'static str, stated: u64 },
    /// A compressed payload decodes to fewer bytes than its length states.
    #[error("AHR {field}: decompressed size mismatch: states {stated} bytes, decodes to {decoded}")]
    DecodesShort {
        field: &'static str,
        stated: u64,
        /// The bytes the payload decoded to.
        decoded: u64,
    },
    /// Memory for a length within the limit could not be reserved.
    #[error("AHR {field}: could not reserve memory for the {stated} bytes it states")]
    AllocationFailed { field: &'static str, stated: u64 },
    /// Decoding the payload would take this reading of the stream past its
    /// decode budget ([`DecodeBudget`]).
    #[error(
        "AHR {field} states {stated} bytes to decode, past the {budget}-byte decode budget \
         ({used} bytes decoded so far)"
    )]
    OverBudget {
        field: &'static str,
        stated: u64,
        /// The bytes this reading decoded before it.
        used: u64,
        /// The reading's decode budget.
        budget: u64,
    },
    /// A `RESIZE` record states a terminal without columns or rows.
    #[error(
        "AHR RESIZE states a {cols}x{rows} terminal; a terminal has at least one column and one row"
    )]
    TerminalSizeZero { cols: u16, rows: u16 },
    /// A `RESIZE` record states a terminal over [`MAX_TERMINAL_COLS`],
    /// [`MAX_TERMINAL_ROWS`] or [`MAX_TERMINAL_CELLS`].
    #[error(
        "AHR RESIZE states a {cols}x{rows} terminal, over the limit of {MAX_TERMINAL_COLS} \
         columns, {MAX_TERMINAL_ROWS} rows and {MAX_TERMINAL_CELLS} cells"
    )]
    TerminalSizeOverLimit { cols: u16, rows: u16 },
}

impl AhrLengthError {
    /// The [`io::ErrorKind`] readers return it under.
    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::PastInput { .. } | Self::CountPastInput { .. } => io::ErrorKind::UnexpectedEof,
            Self::AllocationFailed { .. } => io::ErrorKind::OutOfMemory,
            Self::OverLimit { .. }
            | Self::DecodesPastStated { .. }
            | Self::DecodesShort { .. }
            | Self::OverBudget { .. }
            | Self::TerminalSizeZero { .. }
            | Self::TerminalSizeOverLimit { .. } => io::ErrorKind::InvalidData,
        }
    }

    /// The refusal `error` carries, when a length check made it. For the
    /// `anyhow` chains of the snapshot payload reader, look through the chain:
    /// `err.chain().filter_map(|e| e.downcast_ref::<io::Error>()).find_map(AhrLengthError::of)`.
    pub fn of(error: &io::Error) -> Option<&AhrLengthError> {
        error.get_ref()?.downcast_ref()
    }
}

impl From<AhrLengthError> for io::Error {
    fn from(error: AhrLengthError) -> Self {
        io::Error::new(error.kind(), error)
    }
}

/// What a reader of an AHR stream may still decode (specs/ah-agent-record.md
/// §5.1.4).
///
/// Each decode is charged the length it states before it starts, and a
/// decode stops at that length ([`decompress_stated`]), so a reader never
/// decodes past its budget: the decode that would is refused with
/// [`AhrLengthError::OverBudget`] instead, whatever was decoded before it.
/// A block is charged [`BLOCK_DECODE_COPIES`] times its decoded length.
///
/// A budget may also grow with the compressed bytes its reader reads
/// ([`Self::scaled`], [`Self::credit_input`]), so that a recording reader
/// decodes in proportion to the file it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeBudget {
    limit: u64,
    used: u64,
    per_input_byte: u64,
    input: u64,
}

impl DecodeBudget {
    /// A budget of `limit` bytes, none of them used.
    pub const fn new(limit: u64) -> Self {
        Self::scaled(limit, 0)
    }

    /// A budget of `floor` bytes, or `per_input_byte` times the compressed
    /// bytes credited to it ([`Self::credit_input`]) when that is more.
    pub const fn scaled(floor: u64, per_input_byte: u64) -> Self {
        Self {
            limit: floor,
            used: 0,
            per_input_byte,
            input: 0,
        }
    }

    /// The budget a new recording reader (`AhrReader`) takes: the floor
    /// [`Self::recording_limit`] sets, growing by [`RECORDING_DECODE_RATIO`]
    /// bytes for each compressed byte it reads.
    pub fn recording() -> Self {
        Self::scaled(Self::recording_limit(), RECORDING_DECODE_RATIO)
    }

    /// The floor of a new recording reader's budget:
    /// [`RECORDING_DECODE_BUDGET_ENV`] when it holds a byte count,
    /// [`DEFAULT_RECORDING_DECODE_BUDGET`] otherwise.
    pub fn recording_limit() -> u64 {
        Self::limit_from(
            RECORDING_DECODE_BUDGET_ENV,
            DEFAULT_RECORDING_DECODE_BUDGET,
            std::env::var_os(RECORDING_DECODE_BUDGET_ENV).as_deref(),
        )
    }

    /// Credits `bytes` of compressed input read, for a [`Self::scaled`]
    /// budget.
    pub fn credit_input(&mut self, bytes: u64) {
        self.input = self.input.saturating_add(bytes);
    }

    /// A budget that refuses nothing: for a reading that keeps nothing it
    /// decodes and reads a stream its own process wrote, as the writer's
    /// reopen scan does.
    pub const fn unlimited() -> Self {
        Self::new(u64::MAX)
    }

    /// The limit a new snapshot-payload reader or writer takes:
    /// [`PAYLOAD_DECODE_BUDGET_ENV`] when it holds a byte count,
    /// [`DEFAULT_PAYLOAD_DECODE_BUDGET`] otherwise.
    pub fn payload_limit() -> u64 {
        Self::limit_from(
            PAYLOAD_DECODE_BUDGET_ENV,
            DEFAULT_PAYLOAD_DECODE_BUDGET,
            std::env::var_os(PAYLOAD_DECODE_BUDGET_ENV).as_deref(),
        )
    }

    /// The limit `value` of the environment variable `variable` sets: a
    /// decimal byte count, or `default` when it is unset or not one.
    fn limit_from(variable: &str, default: u64, value: Option<&std::ffi::OsStr>) -> u64 {
        let Some(value) = value else {
            return default;
        };
        match value.to_str().and_then(|value| value.trim().parse::<u64>().ok()) {
            Some(limit) => limit,
            None => {
                tracing::warn!(
                    variable,
                    ?value,
                    default,
                    "ignoring an AHR decode budget that is not a byte count"
                );
                default
            }
        }
    }

    /// The bytes this budget allows in all, so far: its floor, or what the
    /// compressed input credited to a [`Self::scaled`] budget allows.
    pub const fn limit(&self) -> u64 {
        let scaled = self.per_input_byte.saturating_mul(self.input);
        if scaled > self.limit {
            scaled
        } else {
            self.limit
        }
    }

    /// The bytes charged so far.
    pub const fn used(&self) -> u64 {
        self.used
    }

    /// Charges a decode of the `stated` bytes `field` announces, before it
    /// starts, or refuses it when it would pass the budget.
    pub fn charge(&mut self, field: &'static str, stated: u64) -> io::Result<()> {
        match self.used.checked_add(stated) {
            Some(total) if total <= self.limit() => {
                self.used = total;
                Ok(())
            }
            _ => Err(AhrLengthError::OverBudget {
                field,
                stated,
                used: self.used,
                budget: self.limit(),
            }
            .into()),
        }
    }
}

/// Refuses a terminal size outside the bounds `RESIZE` records keep to
/// (specs/ah-agent-record.md §5.1.4): no axis of 0, no more than
/// [`MAX_TERMINAL_COLS`] columns or [`MAX_TERMINAL_ROWS`] rows, and no more
/// than [`MAX_TERMINAL_CELLS`] cells. Replay sizes its terminal grid from a
/// recording's sizes, so readers check them as they parse a record, and the
/// writer before it writes one.
pub fn check_terminal_size(cols: u16, rows: u16) -> io::Result<()> {
    if cols == 0 || rows == 0 {
        return Err(AhrLengthError::TerminalSizeZero { cols, rows }.into());
    }
    if cols > MAX_TERMINAL_COLS
        || rows > MAX_TERMINAL_ROWS
        || u32::from(cols) * u32::from(rows) > MAX_TERMINAL_CELLS
    {
        return Err(AhrLengthError::TerminalSizeOverLimit { cols, rows }.into());
    }
    Ok(())
}

/// `stated`, refused over [`MAX_STATED_LEN`], as a `usize`.
pub(crate) fn checked_stated_len(field: &'static str, stated: u64) -> io::Result<usize> {
    let over = || AhrLengthError::OverLimit {
        field,
        stated,
        limit: MAX_STATED_LEN,
    };
    if stated > MAX_STATED_LEN {
        return Err(over().into());
    }
    usize::try_from(stated).map_err(|_| over().into())
}

/// Up to `max` bytes from `r`, fewer when its input ends first.
///
/// Memory follows the bytes that arrive: the first reservation is at most
/// [`FIRST_RESERVE`], and each further one doubles what arrived, never past
/// `max`. Each is a `try_reserve`, so memory the host cannot give is an
/// [`AhrLengthError::AllocationFailed`], not an abort.
fn read_up_to<R: Read + ?Sized>(
    r: &mut R,
    max: usize,
    field: &'static str,
    stated: u64,
) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut filled = 0;
    while filled < max {
        if filled == buf.len() {
            let grow = filled.max(FIRST_RESERVE).min(max - filled);
            buf.try_reserve_exact(grow)
                .map_err(|_| AhrLengthError::AllocationFailed { field, stated })?;
            buf.resize(filled + grow, 0);
        }
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

/// The `stated` bytes a length field announces, read from `r`.
///
/// Refuses `stated` over [`MAX_STATED_LEN`] before reading anything
/// ([`AhrLengthError::OverLimit`]). Below it, memory follows the bytes that
/// arrive, as for any read here, so a length the input does not back costs
/// what the input holds, and the input ending first is
/// [`AhrLengthError::PastInput`] (`UnexpectedEof`, what `read_exact` gave).
pub fn read_stated<R: Read + ?Sized>(
    r: &mut R,
    field: &'static str,
    stated: u64,
) -> io::Result<Vec<u8>> {
    let len = checked_stated_len(field, stated)?;
    let bytes = read_up_to(r, len, field, stated)?;
    if bytes.len() < len {
        return Err(AhrLengthError::PastInput {
            field,
            stated,
            available: bytes.len() as u64,
        }
        .into());
    }
    Ok(bytes)
}

/// The `stated` bytes the Brotli payload `compressed` decodes to, charged to
/// `budget`.
///
/// Refuses `stated` over [`MAX_STATED_LEN`], and then `stated` past what
/// `budget` has left ([`AhrLengthError::OverBudget`]), before decoding. Memory
/// follows the decoder's output, as for any read here, and decoding stops one
/// byte past `stated`, so a payload that decodes to gigabytes (a "Brotli
/// bomb") costs what its length states: [`AhrLengthError::DecodesPastStated`],
/// and [`AhrLengthError::DecodesShort`] for one that decodes to less.
pub fn decompress_stated(
    compressed: &[u8],
    field: &'static str,
    stated: u64,
    budget: &mut DecodeBudget,
) -> io::Result<Vec<u8>> {
    decompress_charging(compressed, field, stated, stated, budget)
}

/// The Records Segment of a block, the `stated` bytes (its `uncompressed_len`)
/// its payload `compressed` decodes to, as [`decompress_stated`] decodes it,
/// charged [`BLOCK_DECODE_COPIES`] times `stated`: the records the caller
/// parses from the segment copy it while it is held. The compressed bytes are
/// credited to `budget` first ([`DecodeBudget::credit_input`]).
pub fn decompress_block_segment(
    compressed: &[u8],
    stated: u64,
    budget: &mut DecodeBudget,
) -> io::Result<Vec<u8>> {
    budget.credit_input(compressed.len() as u64);
    decompress_charging(
        compressed,
        "block uncompressed_len",
        stated,
        stated.saturating_mul(BLOCK_DECODE_COPIES),
        budget,
    )
}

/// [`decompress_stated`], charging `charge` bytes for it.
fn decompress_charging(
    compressed: &[u8],
    field: &'static str,
    stated: u64,
    charge: u64,
    budget: &mut DecodeBudget,
) -> io::Result<Vec<u8>> {
    let len = checked_stated_len(field, stated)?;
    budget.charge(field, charge)?;
    let mut decoder = brotli::Decompressor::new(compressed, 4096);
    let decoded = read_up_to(&mut decoder, len, field, stated)?;
    if decoded.len() < len {
        return Err(AhrLengthError::DecodesShort {
            field,
            stated,
            decoded: decoded.len() as u64,
        }
        .into());
    }
    // One byte more tells a payload that decodes past what it states.
    let mut probe = [0u8; 1];
    loop {
        match decoder.read(&mut probe) {
            Ok(0) => return Ok(decoded),
            Ok(_) => return Err(AhrLengthError::DecodesPastStated { field, stated }.into()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Appends `item` to `list`, a list whose length a stream states, growing it
/// with `try_reserve`: a failed allocation is an
/// [`AhrLengthError::AllocationFailed`], not an abort.
pub(crate) fn push_counted<T>(
    list: &mut Vec<T>,
    item: T,
    field: &'static str,
    stated: u64,
) -> io::Result<()> {
    if list.len() == list.capacity() {
        list.try_reserve(list.len().max(16))
            .map_err(|_| AhrLengthError::AllocationFailed { field, stated })?;
    }
    list.push(item);
    Ok(())
}

/// An empty list for the `stated` items a stream counts, with room reserved
/// for at most [`FIRST_ITEMS`] of them, and for no more than `input_len`
/// bytes could hold at `min_item_len` bytes each.
pub(crate) fn counted_list<T>(
    field: &'static str,
    stated: u64,
    input_len: Option<usize>,
    min_item_len: usize,
) -> io::Result<Vec<T>> {
    let mut first = usize::try_from(stated).unwrap_or(usize::MAX).min(FIRST_ITEMS);
    if let Some(input_len) = input_len {
        first = first.min(input_len / min_item_len.max(1));
    }
    let mut list = Vec::new();
    list.try_reserve_exact(first)
        .map_err(|_| AhrLengthError::AllocationFailed { field, stated })?;
    Ok(list)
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
        let bytes = read_stated(&mut r, "DATA len", u64::from(len))?;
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
        // Replay sizes its terminal grid from these: refused outside the
        // bounds of specs/ah-agent-record.md §5.1.4 as the record parses.
        check_terminal_size(cols, rows)?;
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
        let bytes = read_stated(&mut r, "INPUT len", u64::from(len))?;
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
        let label_len = r.read_u16::<LittleEndian>()?;
        let label_bytes = read_stated(&mut r, "SNAPSHOT label", u64::from(label_len))?;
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
        let json = read_stated(&mut r, "SNAPSHOT_MANIFEST len", u64::from(len))?;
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
        let algorithm_len = r.read_u8()?;
        let hash_len = r.read_u16::<LittleEndian>()?;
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
        // Both sizes are refused over the limit before anything is read for
        // them: `compressed_size` sizes the bytes below, `uncompressed_size`
        // what a reader decodes them to (`snapshot_payload`).
        checked_stated_len("SNAPSHOT_BLOB compressed_size", compressed_size)?;
        checked_stated_len("SNAPSHOT_BLOB uncompressed_size", uncompressed_size)?;
        let algorithm_bytes =
            read_stated(&mut r, "SNAPSHOT_BLOB algorithm", u64::from(algorithm_len))?;
        let hash_bytes = read_stated(&mut r, "SNAPSHOT_BLOB hash", u64::from(hash_len))?;
        let bytes = read_stated(&mut r, "SNAPSHOT_BLOB compressed_size", compressed_size)?;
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
        const FIELD: &str = "SNAPSHOT_INDEX count";
        let count = r.read_u32::<LittleEndian>()?;
        // The list grows as entries arrive, each of which takes at least
        // `SNAPSHOT_INDEX_ENTRY_MIN_LEN` bytes of input: the count reserves
        // nothing beyond a first few.
        let mut entries =
            counted_list(FIELD, u64::from(count), None, SNAPSHOT_INDEX_ENTRY_MIN_LEN)?;
        for _ in 0..count {
            let entry = Self::read_entry(&mut r).map_err(|error| {
                if error.kind() == io::ErrorKind::UnexpectedEof
                    && AhrLengthError::of(&error).is_none()
                {
                    AhrLengthError::CountPastInput {
                        field: FIELD,
                        stated: u64::from(count),
                        found: entries.len() as u64,
                    }
                    .into()
                } else {
                    error
                }
            })?;
            push_counted(&mut entries, entry, FIELD, u64::from(count))?;
        }
        Ok(Self { header, entries })
    }

    fn read_entry<R: Read>(r: &mut R) -> io::Result<SnapshotIndexEntry> {
        let hash_len = r.read_u16::<LittleEndian>()?;
        let block_offset = r.read_u64::<LittleEndian>()?;
        let record_index = r.read_u32::<LittleEndian>()?;
        let hash_bytes = read_stated(r, "SNAPSHOT_INDEX hash", u64::from(hash_len))?;
        let hash = String::from_utf8(hash_bytes).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid UTF-8 in snapshot index hash: {err}"),
            )
        })?;
        Ok(SnapshotIndexEntry {
            hash,
            block_offset,
            record_index,
        })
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
        let payload_len = r.read_u32::<LittleEndian>()?;
        let payload = read_stated(&mut r, "AGENT_EVENT payload", u64::from(payload_len))?;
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
    /// The bytes this record takes on the wire, its header included.
    pub fn wire_len(&self) -> u64 {
        let body = match self {
            Record::Data(r) => 8 + 4 + r.bytes.len(),
            Record::Resize(_) => 4,
            Record::Input(r) => 4 + r.bytes.len(),
            Record::Mark(_) => 8,
            // snapshot_id, anchor_byte, the two event indices, label_len.
            Record::Snapshot(r) => 8 + 8 + 4 + 4 + 2 + r.label.len(),
            // event_idx, kind tag, payload_len.
            Record::AgentEvent(r) => 4 + 1 + 4 + r.payload.len(),
            Record::SnapshotManifest(r) => 4 + r.json.len(),
            // alg_len, hash_len, compressed, the two sizes.
            Record::SnapshotBlob(r) => {
                1 + 2 + 1 + 8 + 8 + r.algorithm.len() + r.hash.len() + r.bytes.len()
            }
            Record::SnapshotIndex(r) => {
                4 + r.entries.iter().map(|entry| 2 + 8 + 4 + entry.hash.len()).sum::<usize>()
            }
        };
        (REC_HEADER_WIRE_LEN as u64).saturating_add(body as u64)
    }

    /// Refuses a record no reader would read back as written
    /// (specs/ah-agent-record.md §5.1.4), before a writer takes it: one over
    /// [`MAX_BLOCK_RECORDS_LEN`] (a block holding it would state a length
    /// over [`MAX_STATED_LEN`]), a length its wire field cannot hold (the
    /// writer would truncate it and corrupt the stream), a length that
    /// disagrees with the bytes after it, a `SNAPSHOT_BLOB` size over
    /// [`MAX_STATED_LEN`], and a `RESIZE` outside [`check_terminal_size`].
    pub fn check_writable(&self) -> io::Result<()> {
        fn fits(field: &'static str, len: usize, limit: u64) -> io::Result<()> {
            if len as u64 > limit {
                return Err(AhrLengthError::OverLimit {
                    field,
                    stated: len as u64,
                    limit,
                }
                .into());
            }
            Ok(())
        }
        fn agrees(field: &'static str, stated: u64, actual: usize) -> io::Result<()> {
            if stated != actual as u64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("AHR {field} is {stated} but {actual} bytes follow it"),
                ));
            }
            Ok(())
        }

        let wire_len = self.wire_len();
        if wire_len > MAX_BLOCK_RECORDS_LEN {
            return Err(AhrLengthError::OverLimit {
                field: "record",
                stated: wire_len,
                limit: MAX_BLOCK_RECORDS_LEN,
            }
            .into());
        }
        match self {
            Record::Data(r) => agrees("DATA len", u64::from(r.len), r.bytes.len()),
            Record::Input(r) => agrees("INPUT len", u64::from(r.len), r.bytes.len()),
            Record::Resize(r) => check_terminal_size(r.cols, r.rows),
            Record::Snapshot(r) => fits("SNAPSHOT label", r.label.len(), u64::from(u16::MAX)),
            Record::SnapshotManifest(r) => {
                agrees("SNAPSHOT_MANIFEST len", u64::from(r.len), r.json.len())
            }
            Record::SnapshotBlob(r) => {
                fits(
                    "SNAPSHOT_BLOB algorithm",
                    r.algorithm.len(),
                    u64::from(u8::MAX),
                )?;
                fits("SNAPSHOT_BLOB hash", r.hash.len(), u64::from(u16::MAX))?;
                agrees(
                    "SNAPSHOT_BLOB compressed_size",
                    r.compressed_size,
                    r.bytes.len(),
                )?;
                checked_stated_len("SNAPSHOT_BLOB uncompressed_size", r.uncompressed_size)?;
                if !r.compressed {
                    agrees(
                        "SNAPSHOT_BLOB uncompressed_size",
                        r.uncompressed_size,
                        r.bytes.len(),
                    )?;
                }
                Ok(())
            }
            Record::SnapshotIndex(r) => r.entries.iter().try_for_each(|entry| {
                fits("SNAPSHOT_INDEX hash", entry.hash.len(), u64::from(u16::MAX))
            }),
            Record::Mark(_) | Record::AgentEvent(_) => Ok(()),
        }
    }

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

    // -----------------------------------------------------------------------
    // Lengths an AHR stream states
    // -----------------------------------------------------------------------

    /// The refusal a length check put in `error`.
    fn refusal(error: &io::Error) -> &AhrLengthError {
        AhrLengthError::of(error).unwrap_or_else(|| panic!("not a length refusal: {error:?}"))
    }

    /// Each refusal travels inside an `io::Error` of the kind its callers
    /// already handle, and comes back out of it unchanged.
    #[test]
    fn length_refusals_keep_their_error_kinds() {
        let cases = [
            (
                AhrLengthError::OverLimit {
                    field: "f",
                    stated: 2,
                    limit: 1,
                },
                io::ErrorKind::InvalidData,
            ),
            (
                AhrLengthError::PastInput {
                    field: "f",
                    stated: 2,
                    available: 1,
                },
                io::ErrorKind::UnexpectedEof,
            ),
            (
                AhrLengthError::CountPastInput {
                    field: "f",
                    stated: 2,
                    found: 1,
                },
                io::ErrorKind::UnexpectedEof,
            ),
            (
                AhrLengthError::DecodesPastStated {
                    field: "f",
                    stated: 1,
                },
                io::ErrorKind::InvalidData,
            ),
            (
                AhrLengthError::DecodesShort {
                    field: "f",
                    stated: 2,
                    decoded: 1,
                },
                io::ErrorKind::InvalidData,
            ),
            (
                AhrLengthError::AllocationFailed {
                    field: "f",
                    stated: 1,
                },
                io::ErrorKind::OutOfMemory,
            ),
        ];
        for (made, kind) in cases {
            assert_eq!(made.kind(), kind, "{made:?}");
            let error = io::Error::from(made.clone());
            assert_eq!(error.kind(), kind, "{made:?}");
            assert_eq!(AhrLengthError::of(&error), Some(&made));
            assert!(error.to_string().starts_with("AHR f"), "{error}");
        }
        let plain = io::Error::from(io::ErrorKind::UnexpectedEof);
        assert_eq!(AhrLengthError::of(&plain), None);
        let other = io::Error::new(io::ErrorKind::InvalidData, "another error");
        assert_eq!(AhrLengthError::of(&other), None);
    }

    /// A length reads exactly its bytes and leaves the rest of the input; an
    /// input that ends first is `PastInput`, under `UnexpectedEof`, the kind
    /// `read_exact` gave, so a reader that stops at a torn tail still does.
    #[test]
    fn read_stated_reads_exactly_and_refuses_a_short_input() {
        let mut input = Cursor::new(b"abcdef".to_vec());
        assert_eq!(read_stated(&mut input, "f", 4).unwrap(), b"abcd");
        assert_eq!(input.position(), 4);
        assert_eq!(read_stated(&mut input, "f", 0).unwrap(), b"");
        let error = read_stated(&mut input, "f", 3).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(
            refusal(&error),
            &AhrLengthError::PastInput {
                field: "f",
                stated: 3,
                available: 2,
            }
        );
    }

    /// A length over the limit, up to the largest a u64 can state, is refused
    /// before the input is touched. The limit itself is honoured: an input
    /// that does not back it is read to its end and is `PastInput`.
    #[test]
    fn read_stated_refuses_over_the_limit_before_reading() {
        for stated in [MAX_STATED_LEN + 1, u64::from(u32::MAX), u64::MAX] {
            let mut input = Cursor::new(vec![7u8; 8]);
            let error = read_stated(&mut input, "f", stated).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                refusal(&error),
                &AhrLengthError::OverLimit {
                    field: "f",
                    stated,
                    limit: MAX_STATED_LEN,
                }
            );
            assert_eq!(input.position(), 0, "{stated}: nothing is read");
        }
        assert_eq!(
            checked_stated_len("f", MAX_STATED_LEN).unwrap() as u64,
            MAX_STATED_LEN
        );
        let mut input = Cursor::new(vec![7u8; 8]);
        let error = read_stated(&mut input, "f", MAX_STATED_LEN).unwrap_err();
        assert_eq!(
            refusal(&error),
            &AhrLengthError::PastInput {
                field: "f",
                stated: MAX_STATED_LEN,
                available: 8,
            }
        );
    }

    /// A reader that hands over one byte per call, with an interruption
    /// before each: the least a `Read` may do.
    struct Trickle<'a> {
        bytes: &'a [u8],
        interrupt: bool,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let (Some(slot), Some((byte, rest))) = (buf.first_mut(), self.bytes.split_first())
            else {
                return Ok(0);
            };
            *slot = *byte;
            self.bytes = rest;
            Ok(1)
        }
    }

    /// Short and interrupted reads still deliver every stated byte, and the
    /// end of the input is still found.
    #[test]
    fn read_stated_survives_short_and_interrupted_reads() {
        let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        let mut input = Trickle {
            bytes: &bytes,
            interrupt: false,
        };
        assert_eq!(read_stated(&mut input, "f", 1000).unwrap(), bytes);
        let mut input = Trickle {
            bytes: &bytes,
            interrupt: false,
        };
        let error = read_stated(&mut input, "f", 1001).unwrap_err();
        assert_eq!(
            refusal(&error),
            &AhrLengthError::PastInput {
                field: "f",
                stated: 1001,
                available: 1000,
            }
        );
    }

    /// A length past the first reservation grows the buffer as its bytes
    /// arrive and returns exactly them.
    #[test]
    fn read_stated_grows_past_the_first_reservation() {
        let len = 2 * FIRST_RESERVE + 3;
        let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let read = read_stated(&mut Cursor::new(&bytes), "f", len as u64).unwrap();
        assert_eq!(read.len(), len);
        assert!(read == bytes, "the bytes read differ from the input");
    }

    fn brotli_of(bytes: &[u8]) -> Vec<u8> {
        let mut compressed = Vec::new();
        {
            let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, 5, 22);
            writer.write_all(bytes).unwrap();
        }
        compressed
    }

    /// A payload decodes to exactly the length it states. One that decodes
    /// to more is refused one byte past it, one that decodes to less is
    /// short, and a length over the limit is refused before decoding.
    #[test]
    fn decompress_stated_holds_a_payload_to_its_stated_length() {
        let text = b"a block of records ".repeat(100);
        let compressed = brotli_of(&text);
        let len = text.len() as u64;
        assert_eq!(
            decompress_stated(&compressed, "f", len, &mut DecodeBudget::unlimited()).unwrap(),
            text
        );

        let error = decompress_stated(&compressed, "f", len - 1, &mut DecodeBudget::unlimited())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            refusal(&error),
            &AhrLengthError::DecodesPastStated {
                field: "f",
                stated: len - 1,
            }
        );
        let error =
            decompress_stated(&compressed, "f", 0, &mut DecodeBudget::unlimited()).unwrap_err();
        assert_eq!(
            refusal(&error),
            &AhrLengthError::DecodesPastStated {
                field: "f",
                stated: 0,
            }
        );

        let error = decompress_stated(&compressed, "f", len + 1, &mut DecodeBudget::unlimited())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            refusal(&error),
            &AhrLengthError::DecodesShort {
                field: "f",
                stated: len + 1,
                decoded: len,
            }
        );

        let error = decompress_stated(
            &compressed,
            "f",
            MAX_STATED_LEN + 1,
            &mut DecodeBudget::unlimited(),
        )
        .unwrap_err();
        assert_eq!(
            refusal(&error),
            &AhrLengthError::OverLimit {
                field: "f",
                stated: MAX_STATED_LEN + 1,
                limit: MAX_STATED_LEN,
            }
        );
    }

    /// Every record whose last field is a stated length: the input ending one
    /// byte short of it is `PastInput` naming the field, under
    /// `UnexpectedEof`, from both record parsers.
    #[test]
    fn record_payload_past_input_names_its_length_field() {
        let entry = SnapshotIndexEntry {
            hash: "abc".to_string(),
            block_offset: 9,
            record_index: 1,
        };
        let records = [
            (
                Record::Data(RecData::new(1, 0, b"output".to_vec())),
                "DATA len",
            ),
            (
                Record::Input(RecInput::new(2, b"keys".to_vec())),
                "INPUT len",
            ),
            (
                Record::Snapshot(RecSnapshot::new(3, 1, 0, None, 0, "label".to_string())),
                "SNAPSHOT label",
            ),
            (
                Record::AgentEvent(RecAgentEvent::new(
                    4,
                    0,
                    EVENT_TAG_AGENT_MESSAGE,
                    b"{}".to_vec(),
                )),
                "AGENT_EVENT payload",
            ),
            (
                Record::SnapshotManifest(RecSnapshotManifest::new(5, b"{}".to_vec())),
                "SNAPSHOT_MANIFEST len",
            ),
            (
                Record::SnapshotBlob(RecSnapshotBlob::new(
                    6,
                    "b3".to_string(),
                    "abc".to_string(),
                    false,
                    5,
                    5,
                    b"hello".to_vec(),
                )),
                "SNAPSHOT_BLOB compressed_size",
            ),
            (
                Record::SnapshotIndex(RecSnapshotIndex::new(7, vec![entry])),
                "SNAPSHOT_INDEX hash",
            ),
        ];
        for (record, field) in records {
            let mut bytes = Vec::new();
            record.write_to(&mut bytes).unwrap();
            bytes.pop();
            let errors = [
                Record::read_from(Cursor::new(&bytes)).unwrap_err(),
                Record::parse_from_bytes(&bytes).unwrap_err(),
            ];
            for error in errors {
                assert_eq!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof,
                    "{field}: {error}"
                );
                match refusal(&error) {
                    AhrLengthError::PastInput {
                        field: refused,
                        stated,
                        available,
                    } => {
                        assert_eq!(*refused, field);
                        assert_eq!(*available + 1, *stated, "{field}");
                    }
                    other => panic!("{field}: {other:?}"),
                }
            }
        }
    }

    /// A snapshot blob's sizes are refused over the limit before anything is
    /// read for them, `uncompressed_size` too: it sizes what a reader decodes
    /// the blob's bytes to.
    #[test]
    fn snapshot_blob_sizes_over_the_limit_are_refused_before_reading() {
        let cases = [
            (u64::MAX, 5, "SNAPSHOT_BLOB compressed_size", u64::MAX),
            (
                MAX_STATED_LEN + 1,
                5,
                "SNAPSHOT_BLOB compressed_size",
                MAX_STATED_LEN + 1,
            ),
            (5, u64::MAX, "SNAPSHOT_BLOB uncompressed_size", u64::MAX),
            (
                5,
                MAX_STATED_LEN + 1,
                "SNAPSHOT_BLOB uncompressed_size",
                MAX_STATED_LEN + 1,
            ),
        ];
        for (compressed_size, uncompressed_size, field, stated) in cases {
            let blob = RecSnapshotBlob::new(
                1,
                "b3".to_string(),
                "abc".to_string(),
                false,
                compressed_size,
                uncompressed_size,
                b"hello".to_vec(),
            );
            let mut bytes = Vec::new();
            blob.write_to(&mut bytes).unwrap();
            let mut input = Cursor::new(&bytes);
            let header = RecHeader::read_from(&mut input).unwrap();
            let error = RecSnapshotBlob::read_from(&mut input, header).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{field}");
            assert_eq!(
                refusal(&error),
                &AhrLengthError::OverLimit {
                    field,
                    stated,
                    limit: MAX_STATED_LEN,
                }
            );
            // Only the fixed fields were read; algorithm, hash and bytes stay.
            let fixed = REC_HEADER_WIRE_LEN + 1 + 2 + 1 + 8 + 8;
            assert_eq!(input.position() as usize, fixed, "{field}");
        }
    }

    /// A snapshot index stating more entries than follow is `CountPastInput`
    /// (`UnexpectedEof`), whatever the count, naming how many there were.
    #[test]
    fn snapshot_index_count_past_input_is_refused() {
        let entry = SnapshotIndexEntry {
            hash: "abc".to_string(),
            block_offset: 9,
            record_index: 1,
        };
        let index = RecSnapshotIndex::new(1, vec![entry.clone(), entry]);
        let mut bytes = Vec::new();
        index.write_to(&mut bytes).unwrap();
        for count in [3u32, u32::MAX] {
            bytes[REC_HEADER_WIRE_LEN..REC_HEADER_WIRE_LEN + 4]
                .copy_from_slice(&count.to_le_bytes());
            let error = Record::parse_from_bytes(&bytes).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "{count}");
            assert_eq!(
                refusal(&error),
                &AhrLengthError::CountPastInput {
                    field: "SNAPSHOT_INDEX count",
                    stated: u64::from(count),
                    found: 2,
                }
            );
        }
    }

    /// A stated count reserves room for at most `FIRST_ITEMS` items, and for
    /// no more than the input could hold; the list then grows as items come.
    #[test]
    fn counted_lists_reserve_what_the_input_can_back() {
        let list: Vec<u64> = counted_list("f", u64::MAX, None, 12).unwrap();
        assert!(list.capacity() >= FIRST_ITEMS, "{}", list.capacity());
        assert!(list.capacity() < 2 * FIRST_ITEMS, "{}", list.capacity());
        let list: Vec<u64> = counted_list("f", u64::MAX, Some(120), 12).unwrap();
        assert!(
            (10..FIRST_ITEMS).contains(&list.capacity()),
            "{}",
            list.capacity()
        );
        let list: Vec<u64> = counted_list("f", 3, Some(1 << 20), 12).unwrap();
        assert!(
            (3..FIRST_ITEMS).contains(&list.capacity()),
            "{}",
            list.capacity()
        );

        let mut list: Vec<u64> = counted_list("f", 5000, Some(0), 12).unwrap();
        for item in 0..5000u64 {
            push_counted(&mut list, item, "f", 5000).unwrap();
        }
        assert_eq!(list, (0..5000u64).collect::<Vec<_>>());
    }

    #[test]
    fn a_decode_budget_keeps_a_running_total_and_refuses_past_it() {
        let mut budget = DecodeBudget::new(10);
        budget.charge("a", 4).unwrap();
        budget.charge("b", 6).unwrap();
        assert_eq!(budget.used(), 10, "the charges add up");
        let error = budget.charge("c", 1).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(matches!(
            AhrLengthError::of(&error),
            Some(AhrLengthError::OverBudget {
                field: "c",
                stated: 1,
                used: 10,
                budget: 10
            })
        ));
        assert_eq!(budget.used(), 10, "a refused charge takes nothing");
        assert!(
            budget.charge("d", 0).is_ok(),
            "nothing more fits a full budget"
        );

        let mut budget = DecodeBudget::new(u64::MAX - 1);
        budget.charge("e", u64::MAX - 1).unwrap();
        assert!(
            budget.charge("f", 2).is_err(),
            "a total past u64 is refused"
        );
        assert!(DecodeBudget::unlimited().charge("g", MAX_STATED_LEN).is_ok());
    }

    #[test]
    fn decompress_stated_charges_the_budget_before_it_decodes() {
        let text = vec![7u8; 4096];
        let compressed = brotli_of(&text);
        let mut budget = DecodeBudget::new(6000);
        assert_eq!(
            decompress_stated(&compressed, "f", 4096, &mut budget).unwrap(),
            text
        );
        assert_eq!(budget.used(), 4096);
        let error = decompress_stated(&compressed, "f", 4096, &mut budget).unwrap_err();
        assert!(matches!(
            AhrLengthError::of(&error),
            Some(AhrLengthError::OverBudget {
                used: 4096,
                budget: 6000,
                ..
            })
        ));
        assert_eq!(budget.used(), 4096, "the refused decode was not charged");
    }

    #[test]
    fn the_payload_budget_comes_from_its_environment_variable() {
        assert_eq!(PAYLOAD_DECODE_BUDGET_ENV, "AH_AHR_PAYLOAD_DECODE_BUDGET");
        let limit = |value: Option<&str>| {
            DecodeBudget::limit_from(
                PAYLOAD_DECODE_BUDGET_ENV,
                DEFAULT_PAYLOAD_DECODE_BUDGET,
                value.map(std::ffi::OsStr::new),
            )
        };
        assert_eq!(limit(None), DEFAULT_PAYLOAD_DECODE_BUDGET);
        assert_eq!(limit(Some("16777216")), 16 << 20);
        assert_eq!(limit(Some(" 42 ")), 42);
        assert_eq!(
            limit(Some("lots")),
            DEFAULT_PAYLOAD_DECODE_BUDGET,
            "not a byte count"
        );
        assert_eq!(
            limit(Some("-1")),
            DEFAULT_PAYLOAD_DECODE_BUDGET,
            "not a byte count"
        );
    }

    #[test]
    fn a_recording_budget_grows_with_the_compressed_input_past_its_floor() {
        assert_eq!(
            RECORDING_DECODE_BUDGET_ENV,
            "AH_AHR_RECORDING_DECODE_BUDGET"
        );
        let mut budget = DecodeBudget::scaled(1000, 10);
        assert_eq!(budget.limit(), 1000, "the floor, before any input");
        budget.credit_input(50);
        assert_eq!(budget.limit(), 1000, "500 is under the floor");
        budget.credit_input(50);
        assert_eq!(budget.limit(), 1000);
        budget.credit_input(1);
        assert_eq!(budget.limit(), 1010, "past the floor, 10 per input byte");
        budget.charge("field", 1010).expect("within the grown budget");
        assert!(budget.charge("field", 1).is_err());
        budget.credit_input(u64::MAX);
        assert_eq!(budget.limit(), u64::MAX, "saturates");

        let mut fixed = DecodeBudget::new(1000);
        fixed.credit_input(1 << 40);
        assert_eq!(fixed.limit(), 1000, "a fixed budget does not grow");
    }

    #[test]
    fn a_block_segment_is_charged_for_its_parsed_copy() {
        let segment = vec![7u8; 4096];
        let compressed = {
            let mut out = Vec::new();
            let mut encoder = brotli::CompressorWriter::new(&mut out, 4096, 1, 22);
            std::io::Write::write_all(&mut encoder, &segment).unwrap();
            drop(encoder);
            out
        };
        let mut budget = DecodeBudget::new(2 * 4096);
        let decoded = decompress_block_segment(&compressed, 4096, &mut budget).unwrap();
        assert_eq!(decoded, segment);
        assert_eq!(budget.used(), BLOCK_DECODE_COPIES * 4096);

        let mut short = DecodeBudget::new(2 * 4096 - 1);
        let error = decompress_block_segment(&compressed, 4096, &mut short).unwrap_err();
        assert!(matches!(
            AhrLengthError::of(&error),
            Some(AhrLengthError::OverBudget { .. })
        ));
        assert_eq!(short.used(), 0, "a refused charge takes nothing");
    }

    #[test]
    fn terminal_sizes_keep_to_their_axis_and_cell_limits() {
        for (cols, rows) in [
            (1, 1),
            (80, 24),
            (MAX_TERMINAL_COLS, 256),
            (1024, MAX_TERMINAL_ROWS),
        ] {
            assert!(check_terminal_size(cols, rows).is_ok(), "{cols}x{rows}");
        }
        for (cols, rows) in [(0, 0), (0, 24), (80, 0)] {
            let error = check_terminal_size(cols, rows).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                AhrLengthError::of(&error),
                Some(&AhrLengthError::TerminalSizeZero { cols, rows })
            );
        }
        for (cols, rows) in [
            (MAX_TERMINAL_COLS + 1, 1),
            (1, MAX_TERMINAL_ROWS + 1),
            (u16::MAX, u16::MAX),
            (MAX_TERMINAL_COLS, MAX_TERMINAL_ROWS),
            (1025, 1024),
        ] {
            let error = check_terminal_size(cols, rows).unwrap_err();
            assert_eq!(
                AhrLengthError::of(&error),
                Some(&AhrLengthError::TerminalSizeOverLimit { cols, rows }),
                "{cols}x{rows}"
            );
        }
    }

    fn every_kind_of_record() -> Vec<Record> {
        vec![
            Record::Data(RecData::new(1, 0, b"out".to_vec())),
            Record::Resize(RecResize::new(2, 80, 24)),
            Record::Input(RecInput::new(3, b"in".to_vec())),
            Record::Mark(RecMark::new(4, 1, 2)),
            Record::Snapshot(RecSnapshot::new(5, 7, 16, Some(3), 4, "label".to_string())),
            Record::AgentEvent(RecAgentEvent::new(
                6,
                0,
                EVENT_TAG_TOOL_EXECUTION,
                b"{}".to_vec(),
            )),
            Record::SnapshotManifest(RecSnapshotManifest::new(7, b"{}".to_vec())),
            Record::SnapshotBlob(RecSnapshotBlob::new(
                8,
                "b3".to_string(),
                "abc".to_string(),
                false,
                5,
                5,
                b"hello".to_vec(),
            )),
            Record::SnapshotIndex(RecSnapshotIndex::new(
                9,
                vec![SnapshotIndexEntry {
                    hash: "abc".to_string(),
                    block_offset: 44,
                    record_index: 0,
                }],
            )),
        ]
    }

    #[test]
    fn a_records_wire_len_is_what_it_writes() {
        for record in every_kind_of_record() {
            let mut bytes = Vec::new();
            record.write_to(&mut bytes).unwrap();
            assert_eq!(record.wire_len(), bytes.len() as u64, "{record:?}");
            assert!(record.check_writable().is_ok(), "{record:?}");
        }
    }

    #[test]
    fn records_no_reader_reads_back_are_not_writable() {
        // Over the most a block holds: a sparse allocation, never touched.
        let huge = Record::Data(RecData::new(1, 0, vec![0; MAX_BLOCK_RECORDS_LEN as usize]));
        let error = huge.check_writable().unwrap_err();
        assert!(matches!(
            AhrLengthError::of(&error),
            Some(AhrLengthError::OverLimit {
                field: "record",
                limit: MAX_BLOCK_RECORDS_LEN,
                ..
            })
        ));

        let mut data = RecData::new(1, 0, b"abc".to_vec());
        data.len = 4;
        assert_eq!(
            Record::Data(data).check_writable().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let label = Record::Snapshot(RecSnapshot::new(1, 1, 0, None, 0, "x".repeat(70_000)));
        assert!(matches!(
            AhrLengthError::of(&label.check_writable().unwrap_err()),
            Some(AhrLengthError::OverLimit {
                field: "SNAPSHOT label",
                ..
            })
        ));
        let blob = Record::SnapshotBlob(RecSnapshotBlob::new(
            1,
            "b3".to_string(),
            "abc".to_string(),
            true,
            5,
            MAX_STATED_LEN + 1,
            b"hello".to_vec(),
        ));
        assert!(matches!(
            AhrLengthError::of(&blob.check_writable().unwrap_err()),
            Some(AhrLengthError::OverLimit {
                field: "SNAPSHOT_BLOB uncompressed_size",
                ..
            })
        ));
        let resize = Record::Resize(RecResize::new(1, 0, 24));
        assert!(matches!(
            AhrLengthError::of(&resize.check_writable().unwrap_err()),
            Some(AhrLengthError::TerminalSizeZero { cols: 0, rows: 24 })
        ));
    }
}

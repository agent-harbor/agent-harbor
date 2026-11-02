// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-screen-archive
//!
//! Layer 3 of the **Screen Activity Archive** (SDS16): the `screen-activity`
//! data-source kind's storage. It takes the already-redacted output of the
//! SDS15 capture building blocks ([`ah_screen_activity`]) and
//!
//! 1. holds a **per-trust-mode archive** ([`Archive`], [`TrustMode`]), each
//!    with its own X25519 key pair, reusing SDS4's lockable-history-key custody
//!    unchanged;
//! 2. writes **append-only sealed chunks** ([`ChunkWriter`]): a fresh data key
//!    per chunk, sealed to the archive public key, behind a plaintext chained
//!    header, from a process that holds **no private key** (SAA-AREQ4);
//! 3. **ingests after unlock** into a page-encrypted FTS5 index
//!    ([`ScreenActivityIndex`], [`ingest::ingest_pending`]) and enforces
//!    **retention** by age and size ([`ingest::sweep`]).
//!
//! Spec: `specs/Screen-Activity-Archive.md` (§ "Trust modes", § "Layer 3:
//! storage", § "Layer 4: search") and `specs/Sensitive-Data-Sources.md` § SDS16.
//!
//! ## What is landed vs. outstanding
//!
//! This crate is the archive **library**, tested end to end on Linux. The live
//! capture loop in the daemon, the REST/CLI/MCP read surfaces (SDS17), the
//! retention scheduler, and the macOS/Windows capture readers are wired
//! elsewhere and remain outstanding; see the milestone's Outstanding Tasks.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod archive;
pub mod chunk;
pub mod entry;
pub mod error;
pub mod index;
pub mod ingest;
pub mod org_monitored;
pub mod session;
pub mod trust_mode;

pub use archive::{Archive, UnlockedArchive};
pub use chunk::{CHUNK_FORMAT_VERSION, ChunkHeader, ChunkRef, ChunkWriter};
pub use entry::{EntryTextSource, ScreenEntry};
pub use error::{ArchiveError, ChainBreak, Result};
pub use index::{RetentionPolicy, ScreenActivityIndex, ScreenActivityQuery};
pub use ingest::{IngestReport, SweepReport, ingest_pending, sweep};
pub use org_monitored::{
    LivenessToken, MonitoredOutcome, MonitoringIndicator, OrgMonitorOptions, OrgMonitoredArchiver,
};
pub use session::{
    ActionTimeline, AgentActionLog, AgentSessionArchiveOptions, AgentSessionArchiver,
    RecordOutcome, SkipReason,
};
pub use trust_mode::{SCREEN_ACTIVITY_KIND, TrustMode};

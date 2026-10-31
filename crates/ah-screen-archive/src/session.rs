// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **agent-session archiver** (SDS18): capture an agent desktop session
//! into the `agent-session` archive, each entry linked to the agent action
//! that preceded it.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 2: the capture tool"
//! ("for agent sessions: the session id, and the agent action that preceded
//! the change (from the automation log), so a reviewer can see cause and
//! effect") and `specs/Sensitive-Data-Sources.md` § SDS18.
//!
//! # What this composes (it reinvents nothing)
//!
//! - **SDS15 capture** ([`ah_screen_activity::snapshot`]): the caller hands in
//!   a [`Snapshot`] already produced by `capture_focused`/`capture_display`,
//!   so every exclusion was applied before anything left the building block
//!   (SAA-AREQ5). This archiver only turns the already-redacted snapshot into
//!   an entry; it never reads the screen itself.
//! - **SDS16 storage** ([`crate::Archive`], [`crate::ChunkWriter`]): entries
//!   are sealed into the append-only chained chunks of the **`agent-session`**
//!   archive, which has its own X25519 key and is encrypted to the launching
//!   user (the archiver holds only the public key — SAA-AREQ4). Sealing and
//!   chaining are the landed chunk writer's; this module does not touch them.
//! - **The agent action log** ([`AgentActionLog`]): the "preceding action" is
//!   looked up from the recorded agent action stream — in production the
//!   `ah_core::observed_events::ObservedEventTimeline`, whose every
//!   `ObservedEvent` carries a stable `id` and a `started_at`. The archiver
//!   depends only on the minimal [`AgentActionLog`] view of it (an `id` for a
//!   capture instant), so the archive crate need not pull in the agent
//!   runtime; the caller adapts the real timeline into an [`ActionTimeline`].
//!
//! # Opt-in
//!
//! Archiving an agent desktop session is **off by default** and opted into per
//! launch or per profile
//! ([`ah_config_types::screen_activity::AgentSessionArchivePolicy`]). The
//! launcher resolves that policy and calls [`AgentSessionArchiver::for_launch`]
//! with the decision: a disabled launch gets no archiver, so a session that did
//! not opt in produces no `agent-session` archive entries at all.

use chrono::{DateTime, Utc};

use ah_screen_activity::snapshot::Snapshot;

use crate::archive::Archive;
use crate::chunk::{ChunkRef, ChunkWriter};
use crate::entry::ScreenEntry;
use crate::error::{ArchiveError, Result};
use crate::trust_mode::TrustMode;

/// The recorded agent action stream, reduced to what the archiver needs: the
/// identity of the action that preceded a capture instant.
///
/// A capture at time `at` is linked to the agent action that was most recently
/// started at or before `at` — "the agent action that preceded the change".
/// The returned identity is the real action's id (the `ObservedEvent.id` of the
/// production timeline), so a reviewer can line the archive entry up against the
/// automation log; it is never an identity this archiver invents.
pub trait AgentActionLog {
    /// The id of the agent action that most recently started at or before
    /// `at`, or `None` when no recorded action precedes that instant.
    fn preceding_action(&self, at: DateTime<Utc>) -> Option<String>;
}

/// An [`AgentActionLog`] backed by a list of `(started_at, action_id)` pairs,
/// built from the recorded agent action stream.
///
/// The production source is `ah_core::observed_events::ObservedEventTimeline`;
/// the caller adapts it with
/// `ActionTimeline::from_actions(timeline.iter().map(|e| (e.started_at, e.id.clone())))`,
/// which keeps this crate free of the agent runtime while still linking to the
/// real action records (their id and start time).
#[derive(Debug, Clone, Default)]
pub struct ActionTimeline {
    /// `(started_at, action_id)` sorted ascending by `started_at`. A stable
    /// sort keeps the recorded order among actions that share an instant, so
    /// ties resolve to the one recorded last.
    actions: Vec<(DateTime<Utc>, String)>,
}

impl ActionTimeline {
    /// Build a timeline from `(started_at, action_id)` pairs in any order.
    pub fn from_actions(actions: impl IntoIterator<Item = (DateTime<Utc>, String)>) -> Self {
        let mut actions: Vec<(DateTime<Utc>, String)> = actions.into_iter().collect();
        // A stable sort so equal-instant actions keep their recorded order.
        actions.sort_by(|a, b| a.0.cmp(&b.0));
        Self { actions }
    }

    /// How many actions the timeline holds.
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// Whether the timeline is empty.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

impl AgentActionLog for ActionTimeline {
    fn preceding_action(&self, at: DateTime<Utc>) -> Option<String> {
        // The number of actions started at or before `at`; the last of them is
        // the preceding action. `partition_point` needs the slice sorted by the
        // same predicate, which `from_actions` guarantees.
        let count = self.actions.partition_point(|(started, _)| *started <= at);
        count.checked_sub(1).map(|idx| self.actions[idx].1.clone())
    }
}

/// How an agent-session archiver groups and stores entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentSessionArchiveOptions {
    /// Store the snapshot's redacted keyframe (PNG) in the entry. Off by
    /// default: the agent-session review timeline is text-first, and an image
    /// is only served later when the reader's grant allows it (SDS17).
    pub capture_images: bool,
    /// Seal a chunk once this many entries have buffered (a bound on the diff
    /// chain and on how much a crash loses). The caller may also
    /// [`AgentSessionArchiver::flush`] on its own cadence (e.g. a few minutes
    /// of activity). Clamped to at least one.
    pub max_entries_per_chunk: usize,
}

impl Default for AgentSessionArchiveOptions {
    fn default() -> Self {
        Self {
            capture_images: false,
            max_entries_per_chunk: 256,
        }
    }
}

/// What recording one snapshot did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordOutcome {
    /// The snapshot became an entry.
    Recorded {
        /// The new entry's id.
        entry_id: String,
        /// The preceding agent action the entry was linked to, if any.
        preceding_action: Option<String>,
        /// The chunk sealed by this call, when the batch filled and flushed.
        flushed: Option<ChunkRef>,
    },
    /// The snapshot carried no content and produced no entry (SAA-AREQ5): an
    /// excluded, discarded or focus-less snapshot never reaches a chunk.
    Skipped(SkipReason),
}

/// Why a snapshot produced no entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// A window the exclusion engine excluded whole (private, deny-listed,
    /// capture-protected, paused, …).
    Excluded,
    /// A snapshot the capture discarded (focus or the window moved mid-capture).
    Discarded,
    /// No window was focused.
    NoFocusedWindow,
}

/// Captures one agent desktop session into its `agent-session` archive, linking
/// each entry to the preceding agent action.
///
/// Holds only the archive's public key (through the [`ChunkWriter`]): it can
/// append sealed chunks but cannot read them back — only the launching user,
/// after unlock, can (SAA-AREQ4).
#[derive(Debug)]
pub struct AgentSessionArchiver {
    session_id: String,
    writer: ChunkWriter,
    options: AgentSessionArchiveOptions,
    pending: Vec<ScreenEntry>,
    batch_start: Option<DateTime<Utc>>,
    batch_end: Option<DateTime<Utc>>,
}

impl AgentSessionArchiver {
    /// Build an archiver for `session_id` over the **`agent-session`** archive.
    ///
    /// # Errors
    ///
    /// [`ArchiveError::Invalid`] when `archive` is not an
    /// [`TrustMode::AgentSession`] archive — a session's capture is encrypted
    /// to the launching user through the agent-session key, never the personal
    /// or organization one — or when the chunk writer cannot be opened.
    pub fn new(
        archive: &Archive,
        session_id: impl Into<String>,
        options: AgentSessionArchiveOptions,
    ) -> Result<Self> {
        if archive.trust_mode() != TrustMode::AgentSession {
            return Err(ArchiveError::Invalid(format!(
                "an agent-session archiver needs an agent-session archive, not a {:?} one",
                archive.trust_mode()
            )));
        }
        Ok(Self {
            session_id: session_id.into(),
            writer: archive.writer()?,
            options,
            pending: Vec::new(),
            batch_start: None,
            batch_end: None,
        })
    }

    /// The opt-in entry point for a launch: `Some(archiver)` when `enabled`,
    /// `None` when the launch or profile did not opt in to archiving agent
    /// sessions, so a session that did not opt in builds no archiver and writes
    /// nothing. See [`ah_config_types::screen_activity::AgentSessionArchivePolicy`].
    ///
    /// # Errors
    ///
    /// As [`Self::new`], when archiving is enabled.
    pub fn for_launch(
        enabled: bool,
        archive: &Archive,
        session_id: impl Into<String>,
        options: AgentSessionArchiveOptions,
    ) -> Result<Option<Self>> {
        if !enabled {
            return Ok(None);
        }
        Self::new(archive, session_id, options).map(Some)
    }

    /// The session this archiver records.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// How many entries are buffered, not yet sealed into a chunk.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Turn one already-redacted [`Snapshot`] (from the SDS15 capture building
    /// block) into an entry linked to the agent action that preceded it, and
    /// buffer it. A full batch is sealed into a chunk before returning.
    ///
    /// `captured_at` is when the state was captured; `actions` is the recorded
    /// agent action stream, consulted for the preceding action at that instant.
    /// An excluded, discarded or focus-less snapshot carries no content and
    /// produces no entry (it is reported as [`RecordOutcome::Skipped`]).
    ///
    /// # Errors
    ///
    /// A keyframe that cannot be encoded, or a chunk that cannot be sealed.
    pub fn record_snapshot(
        &mut self,
        snapshot: &Snapshot,
        captured_at: DateTime<Utc>,
        actions: &dyn AgentActionLog,
    ) -> Result<RecordOutcome> {
        let preceding_action = actions.preceding_action(captured_at);
        let keyframe = self.keyframe_of(snapshot)?;
        let Some(entry) = ScreenEntry::from_snapshot(
            snapshot,
            captured_at,
            Some(self.session_id.clone()),
            preceding_action.clone(),
            keyframe,
        ) else {
            return Ok(RecordOutcome::Skipped(skip_reason(snapshot)));
        };
        let entry_id = entry.entry_id.clone();

        self.batch_start = Some(self.batch_start.map_or(captured_at, |s| s.min(captured_at)));
        self.batch_end = Some(self.batch_end.map_or(captured_at, |e| e.max(captured_at)));
        self.pending.push(entry);

        let flushed = if self.pending.len() >= self.options.max_entries_per_chunk.max(1) {
            self.flush()?
        } else {
            None
        };
        Ok(RecordOutcome::Recorded {
            entry_id,
            preceding_action,
            flushed,
        })
    }

    /// Seal the buffered entries into the next chunk, append-only. Returns the
    /// written chunk, or `None` when nothing was buffered.
    ///
    /// # Errors
    ///
    /// A failure to seal or write the chunk.
    pub fn flush(&mut self) -> Result<Option<ChunkRef>> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        // Both bounds are set whenever `pending` is non-empty.
        let start = self.batch_start.unwrap_or_else(Utc::now);
        let end = self.batch_end.unwrap_or(start);
        let chunk = self.writer.append(&self.pending, start, end)?;
        self.pending.clear();
        self.batch_start = None;
        self.batch_end = None;
        Ok(Some(chunk))
    }

    /// The redacted keyframe PNG to store for `snapshot`, honouring
    /// `capture_images`. Only a captured snapshot with an image yields one.
    fn keyframe_of(&self, snapshot: &Snapshot) -> Result<Option<Vec<u8>>> {
        encode_keyframe(snapshot, self.options.capture_images)
    }
}

/// The redacted keyframe PNG to store for `snapshot`, honouring
/// `capture_images`. Only a captured snapshot that carries an already-redacted
/// image yields one; a text-first capture yields `None`. Shared by every
/// trust-mode archiver so the keyframe-encoding rule lives in one place.
pub(crate) fn encode_keyframe(
    snapshot: &Snapshot,
    capture_images: bool,
) -> Result<Option<Vec<u8>>> {
    if !capture_images {
        return Ok(None);
    }
    let Snapshot::Captured(window) = snapshot else {
        return Ok(None);
    };
    match &window.image {
        Some(frame) => Ok(Some(frame.encode_png().map_err(|e| {
            ArchiveError::Invalid(format!("encode archive keyframe: {e}"))
        })?)),
        None => Ok(None),
    }
}

/// The reason a non-captured snapshot produced no entry. Shared by the
/// trust-mode archivers: an excluded, discarded or focus-less snapshot carries
/// no content out of the SDS15 building block, so it reaches no chunk.
pub(crate) fn skip_reason(snapshot: &Snapshot) -> SkipReason {
    match snapshot {
        Snapshot::Captured(_) => SkipReason::Discarded, // unreachable: Captured yields an entry
        Snapshot::Excluded { .. } => SkipReason::Excluded,
        Snapshot::Discarded { .. } => SkipReason::Discarded,
        Snapshot::NoFocusedWindow => SkipReason::NoFocusedWindow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::<Utc>::UNIX_EPOCH + Duration::seconds(secs)
    }

    #[test]
    fn preceding_action_is_the_latest_at_or_before_the_instant() {
        let log = ActionTimeline::from_actions([
            (at(30), "act-c".to_string()),
            (at(10), "act-a".to_string()),
            (at(20), "act-b".to_string()),
        ]);
        // Before any action: nothing precedes it.
        assert_eq!(log.preceding_action(at(5)), None);
        // Exactly on an action's instant: that action precedes (<=).
        assert_eq!(log.preceding_action(at(10)), Some("act-a".to_string()));
        // Between two: the earlier one.
        assert_eq!(log.preceding_action(at(25)), Some("act-b".to_string()));
        // After the last: the last one.
        assert_eq!(log.preceding_action(at(99)), Some("act-c".to_string()));
    }

    #[test]
    fn an_empty_action_log_links_nothing() {
        let log = ActionTimeline::default();
        assert!(log.is_empty());
        assert_eq!(log.preceding_action(at(42)), None);
    }
}

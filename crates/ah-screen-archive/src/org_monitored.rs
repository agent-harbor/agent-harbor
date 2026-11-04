// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **org-monitored archiver** (SDS19): capture a monitored desktop into the
//! `org-monitored` archive, encrypted to an organization key the vendor never
//! holds, and gated on a persistent, non-covert indicator.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Trust modes" (the
//! `org-monitored` row) and § "SAA-AREQ2: Monitoring is never covert"
//! ("a persistent indicator the monitored person can see says so … Disabling
//! it ends capture instead of hiding it"), and `specs/Sensitive-Data-Sources.md`
//! § SDS19.
//!
//! # What this composes (it reinvents nothing)
//!
//! - **SDS16 storage** ([`crate::Archive`], [`crate::ChunkWriter`]): entries
//!   are sealed into the append-only chained chunks of the **`org-monitored`**
//!   archive, which has its own X25519 key pair and is encrypted to the
//!   organization (the archiver holds only the public key — SAA-AREQ4). The
//!   organization's administrators hold the private key; the vendor and the
//!   capture path never do. Because each trust mode is a separate archive with
//!   its own key, the organization archive is not readable with the user's
//!   personal key, and the personal archive is not readable with the
//!   organization key (SDS16: per-trust-mode archives are mutually
//!   unreadable).
//! - **SDS15 capture** ([`ah_screen_activity::snapshot`]): the caller hands in
//!   a [`Snapshot`] already produced by `capture_focused`/`capture_display`,
//!   so every exclusion was applied before anything left the building block
//!   (SAA-AREQ5). This archiver never reads the screen itself.
//! - **The shared sealing and keyframe rules** are the same free helpers the
//!   agent-session archiver uses ([`crate::session`]); this module adds no new
//!   crypto, chaining or keyframe logic.
//!
//! # Monitoring is never covert (SAA-AREQ2)
//!
//! Organization monitoring captures the screen **for someone other than the
//! person at it**, so it is gated on a [`MonitoringIndicator`]: a persistent
//! on-screen notice the monitored person can see. The archiver consults the
//! indicator **before every capture and every seal**. While the indicator is
//! present, capture proceeds; the moment it is removed — its liveness lowered,
//! its overlay process gone — capture **stops** and seals no further chunks
//! (reported as [`MonitoredOutcome::Halted`], never silently ignored). Removing
//! the indicator ends capture instead of hiding it, and the stop latches: a
//! monitoring session whose mandatory indicator was taken down does not quietly
//! resume.
//!
//! The *library/service seam* is what is landed and tested here: the indicator
//! is a trait the archiver consults, and the enforcement contract (capture
//! halts without it) is proved against an injected liveness token. The actual
//! persistent on-screen overlay widget on every physical display, and the
//! policy-visible-to-the-user UI, are platform/GUI work and remain outstanding
//! (see the milestone's Outstanding Tasks).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};

use ah_screen_activity::snapshot::Snapshot;

use crate::archive::Archive;
use crate::chunk::{ChunkRef, ChunkWriter};
use crate::entry::ScreenEntry;
use crate::error::{ArchiveError, Result};
use crate::session::{SkipReason, encode_keyframe, skip_reason};
use crate::trust_mode::TrustMode;

/// The persistent, non-covert indicator that gates org-monitored capture
/// (SAA-AREQ2).
///
/// Organization monitoring is never covert: while it runs, a persistent
/// indicator the monitored person can see is present on every display. The
/// archiver consults this trait before every capture and every seal; when
/// [`Self::is_present`] returns `false` (the indicator was removed), capture
/// stops. This is the clear trait boundary the enforcement rides on — a real
/// implementation is backed by the on-screen overlay's liveness, and a test
/// drives it directly.
pub trait MonitoringIndicator {
    /// Whether the indicator is currently present and alive on screen. `false`
    /// means the indicator was removed, and capture must stop.
    fn is_present(&self) -> bool;
}

/// A shared liveness token the on-screen indicator overlay raises while it is
/// present on every display, and the platform-neutral core of
/// "disabling the indicator ends capture" (SAA-AREQ2).
///
/// The overlay keeps the token [`Self::raise`]d while it paints the indicator;
/// removing the indicator — the overlay process exiting, its handle dropping,
/// or an explicit [`Self::lower`] — lowers the token, and the archiver's gate
/// then stops capture. The token is cheaply cloneable: the overlay and the
/// archiver hold clones of the same flag. The actual overlay widget that raises
/// it is GUI work (outstanding); the token itself is a real synchronization
/// primitive, not a stand-in.
#[derive(Clone, Debug, Default)]
pub struct LivenessToken(Arc<AtomicBool>);

impl LivenessToken {
    /// A token already raised: the indicator is present.
    pub fn raised() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    /// A token not yet raised: the indicator is absent.
    pub fn lowered() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    /// Mark the indicator present (the overlay is painting).
    pub fn raise(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Mark the indicator removed (the overlay is gone). Capture stops.
    pub fn lower(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    /// Whether the token is currently raised.
    pub fn is_raised(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl MonitoringIndicator for LivenessToken {
    fn is_present(&self) -> bool {
        self.is_raised()
    }
}

/// How an org-monitored archiver groups and stores entries. Mirrors the
/// agent-session options; the two differ only in what they document, so each
/// archiver reads self-contained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgMonitorOptions {
    /// Store the snapshot's redacted keyframe (PNG) in the entry. Off by
    /// default: the monitoring review timeline is text-first, and an image is
    /// only served later when the reader's grant allows it (SDS17).
    pub capture_images: bool,
    /// Seal a chunk once this many entries have buffered (a bound on the diff
    /// chain and on how much a crash loses). The caller may also
    /// [`OrgMonitoredArchiver::flush`] on its own cadence. Clamped to at least
    /// one.
    pub max_entries_per_chunk: usize,
}

impl Default for OrgMonitorOptions {
    fn default() -> Self {
        Self {
            capture_images: false,
            max_entries_per_chunk: 256,
        }
    }
}

/// What recording one snapshot into an org-monitored archive did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitoredOutcome {
    /// The snapshot became an entry.
    Recorded {
        /// The new entry's id.
        entry_id: String,
        /// The chunk sealed by this call, when the batch filled and flushed.
        flushed: Option<ChunkRef>,
    },
    /// The snapshot carried no content and produced no entry (SAA-AREQ5): an
    /// excluded, discarded or focus-less snapshot never reaches a chunk.
    Skipped(SkipReason),
    /// Capture stopped because the persistent indicator was removed
    /// (SAA-AREQ2): no entry was buffered and no chunk was sealed. The stop is
    /// reported here rather than ignored, and it latches — once the mandatory
    /// indicator has been taken down, the monitoring session does not quietly
    /// resume.
    Halted,
}

/// Captures one organization-monitored desktop into its `org-monitored`
/// archive, encrypted to the organization and gated on the persistent
/// indicator.
///
/// Holds only the archive's public key (through the [`ChunkWriter`]): it can
/// append sealed chunks but cannot read them back — only the organization's
/// administrators, who hold the private key, can (SAA-AREQ4). The vendor never
/// holds the organization's private key.
#[derive(Debug)]
pub struct OrgMonitoredArchiver<I: MonitoringIndicator> {
    indicator: I,
    writer: ChunkWriter,
    options: OrgMonitorOptions,
    pending: Vec<ScreenEntry>,
    batch_start: Option<DateTime<Utc>>,
    batch_end: Option<DateTime<Utc>>,
    halted: bool,
}

impl<I: MonitoringIndicator> OrgMonitoredArchiver<I> {
    /// Build an archiver over the **`org-monitored`** archive, gated on
    /// `indicator`.
    ///
    /// # Errors
    ///
    /// [`ArchiveError::Invalid`] when `archive` is not a
    /// [`TrustMode::OrgMonitored`] archive — a monitored capture is always
    /// encrypted to the organization key, never the personal or agent-session
    /// one — or when the chunk writer cannot be opened.
    pub fn new(archive: &Archive, indicator: I, options: OrgMonitorOptions) -> Result<Self> {
        if archive.trust_mode() != TrustMode::OrgMonitored {
            return Err(ArchiveError::Invalid(format!(
                "an org-monitored archiver needs an org-monitored archive, not a {:?} one",
                archive.trust_mode()
            )));
        }
        Ok(Self {
            indicator,
            writer: archive.writer()?,
            options,
            pending: Vec::new(),
            batch_start: None,
            batch_end: None,
            halted: false,
        })
    }

    /// The opt-in entry point for a monitoring session: `Some(archiver)` when
    /// the organization policy `enabled` org-monitored capture, `None` when it
    /// did not, so a machine the organization does not monitor builds no
    /// archiver and writes nothing. The enablement itself is resolved by
    /// [`ah_config_types::screen_activity::OrgMonitoringPolicy`] — an
    /// organization/admin decision a lower-trust layer cannot disable.
    ///
    /// # Errors
    ///
    /// As [`Self::new`], when monitoring is enabled.
    pub fn for_policy(
        enabled: bool,
        archive: &Archive,
        indicator: I,
        options: OrgMonitorOptions,
    ) -> Result<Option<Self>> {
        if !enabled {
            return Ok(None);
        }
        Self::new(archive, indicator, options).map(Some)
    }

    /// Whether capture has stopped because the indicator was removed.
    pub fn halted(&self) -> bool {
        self.halted
    }

    /// How many entries are buffered, not yet sealed into a chunk.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Turn one already-redacted [`Snapshot`] (from the SDS15 capture building
    /// block) into an entry and buffer it — **only while the indicator is
    /// present**. A full batch is sealed into a chunk before returning.
    ///
    /// The indicator is consulted first: if it has been removed, capture has
    /// stopped, nothing is buffered or sealed, and [`MonitoredOutcome::Halted`]
    /// is returned (and latched). An excluded, discarded or focus-less snapshot
    /// carries no content and produces no entry
    /// ([`MonitoredOutcome::Skipped`]).
    ///
    /// # Errors
    ///
    /// A keyframe that cannot be encoded, or a chunk that cannot be sealed.
    pub fn record_snapshot(
        &mut self,
        snapshot: &Snapshot,
        captured_at: DateTime<Utc>,
    ) -> Result<MonitoredOutcome> {
        // SAA-AREQ2: consult the indicator before every capture. A removed
        // indicator stops capture and latches the halt.
        if self.halted || !self.indicator.is_present() {
            self.halted = true;
            return Ok(MonitoredOutcome::Halted);
        }

        let keyframe = encode_keyframe(snapshot, self.options.capture_images)?;
        // Org-monitored entries carry no agent session or preceding action;
        // those belong to the agent-session trust mode (SDS18).
        let Some(entry) = ScreenEntry::from_snapshot(snapshot, captured_at, None, None, keyframe)
        else {
            return Ok(MonitoredOutcome::Skipped(skip_reason(snapshot)));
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
        Ok(MonitoredOutcome::Recorded { entry_id, flushed })
    }

    /// Seal the buffered entries into the next chunk, append-only — **only
    /// while the indicator is present**. Returns the written chunk, or `None`
    /// when nothing was buffered or when capture has stopped.
    ///
    /// The indicator is consulted before sealing (SAA-AREQ2: the gate is
    /// before every seal, not only every capture): if it has been removed,
    /// the buffered entries are **not** sealed, the halt latches, and `None`
    /// is returned — a removed indicator seals no further chunks.
    ///
    /// # Errors
    ///
    /// A failure to seal or write the chunk.
    pub fn flush(&mut self) -> Result<Option<ChunkRef>> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        if self.halted || !self.indicator.is_present() {
            self.halted = true;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liveness_token_tracks_presence() {
        let token = LivenessToken::raised();
        assert!(token.is_present());
        let overlay = token.clone();
        overlay.lower();
        // The archiver's clone sees the overlay's removal.
        assert!(!token.is_present());
        overlay.raise();
        assert!(token.is_present());
        assert!(!LivenessToken::lowered().is_present());
    }
}

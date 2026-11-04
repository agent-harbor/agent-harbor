// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the daemon reaches the per-trust-mode screen-activity archives to serve
//! a search (SDS17).
//!
//! The SDS16 archive library ([`ah_screen_archive`]) holds each trust mode's
//! sealed chunks and, after unlock, a page-encrypted FTS5 index
//! ([`ScreenActivityIndex`]). SDS17 is the read side: `ah history search
//! --source screen-activity` and the MCP tools open that index through the
//! daemon, under the session's grant, budget, masking and audit. This module
//! is the seam the daemon uses to open the index of a trust mode.
//!
//! [`ScreenActivityArchives`] abstracts where the archives live and how their
//! page-encryption key is recovered, so the delivery handler never embeds a
//! passphrase or a path. Production installs a provider whose key custody is
//! the daemon's (the live capture→unlock loop is SDS16's, still outstanding);
//! a host with no archives installs [`NoScreenArchives`], under which every
//! search is governed and audited exactly the same and simply returns no
//! entries.

use std::path::PathBuf;
use std::sync::Arc;

use ah_screen_archive::{Archive, ScreenActivityIndex, TrustMode};

/// The grant marker that additionally allows images in a screen-activity read
/// (SDS17: "Images are returned only when the grant allows them").
///
/// A session's data-source grant lists `screen-activity` to read the archive
/// as masked text; listing this marker as well is the explicit, narrow
/// allowance that lets its keyframe images through, since an image cannot be
/// masked as reliably as text
/// (`specs/Screen-Activity-Archive.md` § "Layer 4: search", and § "Open
/// Questions" → "Images and masking"). It is recognised only by the
/// screen-activity delivery layer; it is not a configured data source, and a
/// read is always governed by the base `screen-activity` source.
pub const SCREEN_ACTIVITY_IMAGES_GRANT: &str = "screen-activity:images";

/// A failure to open a trust mode's archive index.
pub type OpenResult = Result<Option<ScreenActivityIndex>, String>;

/// How the daemon opens the page-encrypted index of a screen-activity trust
/// mode.
#[async_trait::async_trait]
pub trait ScreenActivityArchives: Send + Sync + std::fmt::Debug {
    /// The opened index of `mode`, `Ok(None)` when no archive for that mode
    /// exists on this host, or an error string when one exists but could not
    /// be opened (a wrong key, a corrupt file).
    async fn open_index(&self, mode: TrustMode) -> OpenResult;
}

/// A host with no screen-activity archives: every search is empty. The default
/// in [`crate::data_access::DataAccess`].
#[derive(Debug, Default, Clone, Copy)]
pub struct NoScreenArchives;

#[async_trait::async_trait]
impl ScreenActivityArchives for NoScreenArchives {
    async fn open_index(&self, _mode: TrustMode) -> OpenResult {
        Ok(None)
    }
}

/// A provider that opens the archives under a base directory, recovering each
/// one's page-encryption key with a passphrase the daemon holds.
///
/// This is the shape the production custody takes once the live unlock loop
/// (SDS16) lands: the daemon has unlocked the archive, so it holds the
/// passphrase (or the key) and the archive root. Until then it is the seam
/// the SDS17 tests drive against a seeded archive.
#[derive(Clone)]
pub struct PassphraseScreenArchives {
    base: PathBuf,
    passphrase: Arc<Vec<u8>>,
}

impl std::fmt::Debug for PassphraseScreenArchives {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the passphrase.
        f.debug_struct("PassphraseScreenArchives")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl PassphraseScreenArchives {
    /// Open the archives under `base`, unlocking each with `passphrase`.
    pub fn new(base: impl Into<PathBuf>, passphrase: impl Into<Vec<u8>>) -> Self {
        Self {
            base: base.into(),
            passphrase: Arc::new(passphrase.into()),
        }
    }
}

#[async_trait::async_trait]
impl ScreenActivityArchives for PassphraseScreenArchives {
    async fn open_index(&self, mode: TrustMode) -> OpenResult {
        // A missing archive directory is "no archive for this mode", not an
        // error: a host may capture only some modes.
        if !self.base.join(mode.as_str()).join("archive-lock.json").exists() {
            return Ok(None);
        }
        let archive = Archive::open(&self.base, mode)
            .map_err(|e| format!("open the {mode:?} archive: {e}"))?;
        let unlocked = archive
            .unlock(&self.passphrase)
            .map_err(|e| format!("unlock the {mode:?} archive: {e}"))?;
        let index = ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
            .await
            .map_err(|e| format!("open the {mode:?} archive index: {e}"))?;
        Ok(Some(index))
    }
}

/// The default provider shared through [`crate::data_access::DataAccess`].
pub fn default_archives() -> Arc<dyn ScreenActivityArchives> {
    Arc::new(NoScreenArchives)
}

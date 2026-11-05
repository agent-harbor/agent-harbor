// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A per-trust-mode archive: its X25519 key pair, its sealed-chunk directory
//! and its page-encrypted index path (SDS16).
//!
//! The archive's key custody is the **lockable history key** of SDS4, reused
//! unchanged ([`ah_local_db::chat_history_lock`]): a per-archive X25519
//! recipient key pair whose public key is stored in plaintext and whose private
//! key is wrapped under a passphrase-derived key. The capture tool opens the
//! archive and takes only [`Archive::recipient_public`]; the daemon calls
//! [`Archive::unlock`] with the passphrase to recover the private key and the
//! page-encryption key for the index.
//!
//! Each trust mode is a **separate archive directory with its own key**, so the
//! three modes are mutually unreadable (a key minted for one cannot open
//! another's chunks).
//!
//! On-disk layout under `<base>/<trust-mode>/`:
//!
//! ```text
//! archive-lock.json   the LockedHistoryState (public key + wrapped secrets)
//! archive-meta.json   the archive id, trust mode and format version (plaintext)
//! chunks/             append-only sealed chunk files
//! index.sqlite        the page-encrypted FTS5 index (built after unlock)
//! ```

use ah_local_db::chat_history_lock::{self, LockedHistoryState, UnlockedHistory};
use ah_local_db::secret_file::create_secret_file;
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::wrap::RecipientPublicKey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::chunk::{CHUNK_FORMAT_VERSION, ChunkWriter};
use crate::error::{ArchiveError, Result};
use crate::trust_mode::TrustMode;

/// The plaintext metadata file name.
const META_FILE: &str = "archive-meta.json";
/// The lock-state file name.
const LOCK_FILE: &str = "archive-lock.json";
/// The index database file name.
const INDEX_FILE: &str = "index.sqlite";
/// The chunk directory name.
const CHUNKS_DIR: &str = "chunks";

/// The key material recovered by unlocking an archive: the page-encryption key
/// for the index and the X25519 recipient key pair that opens sealed chunks.
pub type UnlockedArchive = UnlockedHistory;

/// The plaintext metadata of an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ArchiveMeta {
    archive_id: String,
    trust_mode: String,
    format_version: u16,
}

/// A screen activity archive for one trust mode.
#[derive(Debug, Clone)]
pub struct Archive {
    dir: PathBuf,
    trust_mode: TrustMode,
    archive_id: String,
    lock_state: LockedHistoryState,
}

impl Archive {
    /// Create a fresh archive for `mode` under `base`, minting a new X25519 key
    /// pair sealed under `passphrase`. The plaintext history key never leaves
    /// this call (it is wiped on drop); only the capture-facing public key and
    /// the wrapped secrets are persisted.
    pub fn create(base: &Path, mode: TrustMode, passphrase: &[u8]) -> Result<Self> {
        let dir = base.join(mode.as_str());
        if dir.join(LOCK_FILE).exists() {
            return Err(ArchiveError::Malformed(format!(
                "an archive already exists at {}",
                dir.display()
            )));
        }
        std::fs::create_dir_all(dir.join(CHUNKS_DIR))?;

        // A fresh random page-encryption key for the index, locked under the
        // passphrase. The lock also mints the archive's recipient key pair.
        let history_key = SymmetricKey::generate();
        let lock_state = chat_history_lock::lock_history_key(&history_key, passphrase)
            .map_err(|e| ArchiveError::Malformed(format!("lock archive key: {e}")))?;
        let archive_id = hex::encode(&SymmetricKey::generate().as_bytes()[..16]);

        let meta = ArchiveMeta {
            archive_id: archive_id.clone(),
            trust_mode: mode.as_str().to_string(),
            format_version: CHUNK_FORMAT_VERSION,
        };
        // The meta is plaintext (it names the archive, not its content); the
        // lock state is written owner-only because it carries wrapped secrets.
        std::fs::write(dir.join(META_FILE), serde_json::to_vec_pretty(&meta)?)?;
        create_secret_file(
            &dir.join(LOCK_FILE),
            &lock_state
                .to_json()
                .map_err(|e| ArchiveError::Malformed(format!("serialize lock state: {e}")))?,
        )
        .map_err(|e| ArchiveError::Malformed(format!("write lock state: {e}")))?;

        Ok(Self {
            dir,
            trust_mode: mode,
            archive_id,
            lock_state,
        })
    }

    /// Open an existing archive for `mode` under `base`, reading only its
    /// public metadata and lock state (no passphrase needed).
    pub fn open(base: &Path, mode: TrustMode) -> Result<Self> {
        let dir = base.join(mode.as_str());
        let meta: ArchiveMeta = serde_json::from_slice(&std::fs::read(dir.join(META_FILE))?)?;
        if meta.trust_mode != mode.as_str() {
            return Err(ArchiveError::Malformed(format!(
                "archive at {} is trust mode {:?}, not {:?}",
                dir.display(),
                meta.trust_mode,
                mode.as_str()
            )));
        }
        let lock_state = LockedHistoryState::load(&dir.join(LOCK_FILE))
            .map_err(|e| ArchiveError::Malformed(format!("load lock state: {e}")))?;
        Ok(Self {
            dir,
            trust_mode: mode,
            archive_id: meta.archive_id,
            lock_state,
        })
    }

    /// The archive's trust mode.
    pub fn trust_mode(&self) -> TrustMode {
        self.trust_mode
    }

    /// The archive's id.
    pub fn archive_id(&self) -> &str {
        &self.archive_id
    }

    /// The archive directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The sealed-chunk directory.
    pub fn chunks_dir(&self) -> PathBuf {
        self.dir.join(CHUNKS_DIR)
    }

    /// The page-encrypted index path.
    pub fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE)
    }

    /// The archive's recipient public key — all the capture tool ever needs.
    pub fn recipient_public(&self) -> RecipientPublicKey {
        self.lock_state.recipient_public()
    }

    /// The raw 32-byte recipient public key (for distinctness assertions).
    pub fn recipient_public_bytes(&self) -> [u8; 32] {
        self.lock_state.recipient_public
    }

    /// A chunk writer for this archive, resuming the chain from the chunks
    /// already on disk. The writer holds only the public key (SAA-AREQ4).
    pub fn writer(&self) -> Result<ChunkWriter> {
        ChunkWriter::resume(
            self.archive_id.clone(),
            self.trust_mode.as_str(),
            self.recipient_public(),
            self.chunks_dir(),
        )
    }

    /// Recover the page-encryption key and the recipient key pair with the
    /// passphrase. Fails closed under the wrong passphrase.
    pub fn unlock(&self, passphrase: &[u8]) -> Result<UnlockedArchive> {
        chat_history_lock::unlock(&self.lock_state, passphrase)
            .map_err(|e| ArchiveError::Malformed(format!("unlock archive: {e}")))
    }
}

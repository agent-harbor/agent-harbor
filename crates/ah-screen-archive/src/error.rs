// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Errors raised by the screen activity archive store.

use ah_vault_crypto::error::CryptoError;

/// A fault in the append-only chunk chain detected on ingest (SDS16: deletion
/// or reordering is detectable).
///
/// The chain is a forward hash chain: chunk `n`'s plaintext header records a
/// hash of the whole of chunk `n - 1`. A missing file breaks the sequence; a
/// swapped or tampered file breaks a `prev_hash` link or the AEAD binding.
/// Every variant names the sequence position so the daemon can report *where*
/// the archive stopped being trustworthy — and ingest stops there, so nothing
/// after the break is silently accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChainBreak {
    /// A chunk file is missing: the next present chunk's sequence number is
    /// past the one expected, so a chunk between them was deleted.
    #[error("chunk {expected} is missing (next present chunk is {found}); a chunk was deleted")]
    MissingChunk {
        /// The sequence number that should have come next.
        expected: u64,
        /// The sequence number actually found.
        found: u64,
    },
    /// A chunk's recorded sequence number does not match its file name: the
    /// file was moved into another slot (reordering).
    #[error(
        "chunk file {file_seq} holds a header for sequence {header_seq}; chunks were reordered"
    )]
    ReorderedChunk {
        /// The sequence parsed from the file name.
        file_seq: u64,
        /// The sequence recorded inside the header.
        header_seq: u64,
    },
    /// A chunk's `prev_hash` does not match the hash of the preceding chunk:
    /// the preceding chunk was altered, or the chunks were reordered.
    #[error("chunk {seq} does not chain to its predecessor; a chunk was altered or reordered")]
    BrokenLink {
        /// The sequence number of the chunk whose link failed.
        seq: u64,
    },
    /// A chunk's sealed body did not open under the archive key and its own
    /// header as additional data: the body or header was tampered with, or the
    /// body was moved to a different position.
    #[error("chunk {seq} failed to authenticate; its body or header was tampered with")]
    FailedAuthentication {
        /// The sequence number of the chunk that failed to open.
        seq: u64,
    },
}

/// Anything that can go wrong in the archive store.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// A filesystem error.
    #[error("archive I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// A cryptographic failure (sealing, opening, key custody).
    #[error("archive crypto error: {0}")]
    Crypto(CryptoError),
    /// A (de)serialization failure of a header, entry batch or meta row.
    #[error("archive serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    /// A database error from the page-encrypted index.
    #[error("archive index error: {0}")]
    Index(String),
    /// The chunk chain is broken (SDS16 deletion/reordering detection).
    #[error(transparent)]
    Chain(#[from] ChainBreak),
    /// A malformed or inconsistent on-disk archive.
    #[error("malformed archive: {0}")]
    Malformed(String),
    /// A chunk, header or trust mode did not parse.
    #[error("invalid archive input: {0}")]
    Invalid(String),
}

impl From<CryptoError> for ArchiveError {
    fn from(error: CryptoError) -> Self {
        Self::Crypto(error)
    }
}

impl From<sqlx::Error> for ArchiveError {
    fn from(error: sqlx::Error) -> Self {
        Self::Index(error.to_string())
    }
}

/// The result type of the archive store.
pub type Result<T> = std::result::Result<T, ArchiveError>;

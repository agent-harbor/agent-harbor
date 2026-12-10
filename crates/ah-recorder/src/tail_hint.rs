// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The tail hint of an `.ahr` recording: where its verified prefix ends, so a
//! writer that reopens it decodes the last block instead of every block
//! (`specs/ah-agent-record.md` § 5.1.3 "Tail hint"; Hub Hot-Path Performance
//! HHP-M5, audit row I6).
//!
//! The hint is a small file next to the recording (`<recording>.tail`). It is
//! only ever a *hint*: [`crate::writer::AhrWriter::open_append`] trusts it
//! after checking it against the recording (same file, long enough, and the
//! block it names decodes and ends exactly where the hint says the verified
//! prefix ends), and scans the whole file as before when any check fails.
//! So a lost, torn, stale or foreign hint costs a full scan, never a wrong
//! append position.
//!
//! It is written without `fsync`, after the bytes it describes were written
//! (and, on close, synced), and never creates a directory: a recording whose
//! directory was removed gets no hint back.

use std::fs::File;
use std::path::{Path, PathBuf};

/// The suffix appended to a recording's file name to name its tail hint.
pub const TAIL_HINT_SUFFIX: &str = ".tail";

const MAGIC: [u8; 8] = *b"AHRTAIL1";
/// magic, device, inode, verified length, last block offset, PTY byte offset,
/// checksum: seven 8-byte fields.
const ENCODED_LEN: usize = 7 * 8;

/// The path of the tail hint of the recording at `recording`.
pub fn tail_hint_path(recording: &Path) -> PathBuf {
    let mut name = recording.as_os_str().to_os_string();
    name.push(TAIL_HINT_SUFFIX);
    PathBuf::from(name)
}

/// What the hint records about a recording's verified prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TailHint {
    /// The recording's identity when the hint was written
    /// ([`file_identity`]); `(0, 0)` where there is none.
    pub identity: (u64, u64),
    /// The length of the prefix made only of complete, valid blocks.
    pub verified_len: u64,
    /// Where the last block of that prefix starts.
    pub last_block_offset: u64,
    /// The PTY byte offset after the prefix: the `DATA` bytes of all its
    /// blocks, which is what a full scan would recover.
    pub global_byte_off: u64,
}

impl TailHint {
    fn encode(&self) -> [u8; ENCODED_LEN] {
        let mut out = [0_u8; ENCODED_LEN];
        out[..8].copy_from_slice(&MAGIC);
        let fields = [
            self.identity.0,
            self.identity.1,
            self.verified_len,
            self.last_block_offset,
            self.global_byte_off,
        ];
        for (index, field) in fields.iter().enumerate() {
            let start = 8 + index * 8;
            out[start..start + 8].copy_from_slice(&field.to_le_bytes());
        }
        let checksum = fnv1a64(&out[..ENCODED_LEN - 8]);
        out[ENCODED_LEN - 8..].copy_from_slice(&checksum.to_le_bytes());
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != ENCODED_LEN || bytes[..8] != MAGIC {
            return None;
        }
        let field = |index: usize| {
            let start = 8 + index * 8;
            u64::from_le_bytes(bytes[start..start + 8].try_into().expect("8 bytes"))
        };
        if field(5) != fnv1a64(&bytes[..ENCODED_LEN - 8]) {
            return None;
        }
        let hint = Self {
            identity: (field(0), field(1)),
            verified_len: field(2),
            last_block_offset: field(3),
            global_byte_off: field(4),
        };
        (hint.last_block_offset < hint.verified_len).then_some(hint)
    }

    /// The hint at `path`, `None` when it is missing, unreadable or does not
    /// decode (a torn write or another format).
    pub(crate) fn read(path: &Path) -> Option<Self> {
        Self::decode(&std::fs::read(path).ok()?)
    }

    /// Replace the hint at `path`. Best effort: the hint is an optimization,
    /// so a failure (a full disk, a removed directory) is logged at DEBUG and
    /// otherwise ignored. Never creates the parent directory. The hint is
    /// owner-only like its recording (`crate::private_fs`).
    pub(crate) fn write(&self, path: &Path) {
        if let Err(error) = crate::private_fs::write_owner_only(path, &self.encode()) {
            tracing::debug!(path = %path.display(), %error, "AHR tail hint not written");
        }
    }

    /// Remove the hint at `path`; a missing one is not an error.
    pub(crate) fn remove(path: &Path) {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::debug!(path = %path.display(), %error, "stale AHR tail hint not removed");
            }
        }
    }
}

/// The identity of an open file: device and inode on Unix (`fstat(2)`),
/// `(0, 0)` elsewhere, where the hint is checked by its block alone.
pub(crate) fn file_identity(file: &File) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok((0, 0))
    }
}

/// 64-bit FNV-1a (<http://www.isthe.com/chongo/tech/comp/fnv/>): enough to
/// tell a torn or foreign hint from one this module wrote.
fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes.iter().fold(OFFSET_BASIS, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint() -> TailHint {
        TailHint {
            identity: (7, 9),
            verified_len: 4096,
            last_block_offset: 1024,
            global_byte_off: 77,
        }
    }

    #[test]
    fn a_hint_round_trips() {
        assert_eq!(TailHint::decode(&hint().encode()), Some(hint()));
    }

    #[test]
    fn a_torn_or_altered_hint_does_not_decode() {
        let encoded = hint().encode();
        assert_eq!(TailHint::decode(&encoded[..ENCODED_LEN - 1]), None, "torn");
        let mut altered = encoded;
        altered[20] ^= 1;
        assert_eq!(TailHint::decode(&altered), None, "a flipped bit");
        assert_eq!(TailHint::decode(&[0; ENCODED_LEN]), None, "zero-filled");
    }

    #[test]
    fn a_hint_naming_a_block_past_its_prefix_does_not_decode() {
        let bad = TailHint {
            last_block_offset: 4096,
            ..hint()
        };
        assert_eq!(TailHint::decode(&bad.encode()), None);
    }

    #[test]
    fn the_hint_path_appends_the_suffix() {
        assert_eq!(
            tail_hint_path(Path::new("/r/s/events.ahr")),
            PathBuf::from("/r/s/events.ahr.tail")
        );
    }
}

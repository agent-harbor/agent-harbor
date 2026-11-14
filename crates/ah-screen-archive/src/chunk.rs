// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Append-only sealed chunks (SDS16, Layer 3 storage).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 3: storage".
//!
//! The capture tool groups entries into **chunks** (a few minutes of activity).
//! Each chunk file is:
//!
//! ```text
//! u32 header_len (LE) || header_json || sealed_body
//! ```
//!
//! - `header_json` is a small **plaintext** [`ChunkHeader`]: format version,
//!   archive id, trust mode, sequence number, time range and a hash of the
//!   previous chunk. Nothing else is in plaintext. The previous-chunk hash
//!   chains the chunks, so **deletion or reordering is detectable** on ingest.
//! - `sealed_body` is the entry batch, zstd-compressed and sealed with
//!   [`ah_vault_crypto::wrap::seal_to_recipient`]: a **fresh data key per
//!   chunk** seals the batch under the key-committing AEAD, and that data key is
//!   wrapped to the **archive's X25519 public key**. The header bytes are the
//!   AEAD additional data, so a body cannot be moved to another chunk's slot
//!   without the open failing.
//!
//! A [`ChunkWriter`] holds **only the archive public key** (SAA-AREQ4): it can
//! append sealed chunks but cannot open any — not even the ones it just wrote.
//! Opening needs the private key, recovered only by unlocking the archive.

use ah_vault_crypto::wrap::{self, RecipientKeypair, RecipientPublicKey};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::entry::ScreenEntry;
use crate::error::{ArchiveError, ChainBreak, Result};

/// The current on-disk chunk format version.
pub const CHUNK_FORMAT_VERSION: u16 = 1;

/// The largest header this reader will accept, a malformed-input guard.
const MAX_HEADER_LEN: usize = 64 * 1024;
/// The largest entry batch the reader will decompress, a decompression-bomb
/// guard (64 MiB uncompressed, matching the history store).
const MAX_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
/// The zstd level for chunk bodies (matches the SDS3 history payload level).
const ZSTD_LEVEL: i32 = 3;

/// The plaintext header of a chunk file. Everything here is readable without
/// any key; the entries themselves are sealed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkHeader {
    /// [`CHUNK_FORMAT_VERSION`].
    pub format_version: u16,
    /// The archive this chunk belongs to.
    pub archive_id: String,
    /// The trust mode of the archive (`personal`, `agent-session`,
    /// `org-monitored`).
    pub trust_mode: String,
    /// The chunk's sequence number, starting at 0 and strictly increasing.
    pub seq: u64,
    /// The earliest capture time in the chunk.
    pub start_time: DateTime<Utc>,
    /// The latest capture time in the chunk (used by age retention).
    pub end_time: DateTime<Utc>,
    /// The hex hash of the whole of the previous chunk file, or 64 zeros for
    /// the first chunk. This is the chain link that makes deletion and
    /// reordering detectable.
    pub prev_hash: String,
    /// How many entries the sealed body holds.
    pub entry_count: u32,
}

/// The hex hash of a first chunk's (absent) predecessor: 32 zero bytes.
pub fn genesis_hash() -> String {
    hex::encode([0u8; 32])
}

/// The hash of a whole chunk file's bytes, as the next chunk's `prev_hash`.
pub fn chunk_hash(bytes: &[u8]) -> String {
    hex::encode(blake3::hash(bytes).as_bytes())
}

/// The canonical JSON encoding of a header (serde preserves field order, so two
/// encodings of the same header are byte-identical — required because the bytes
/// are the AEAD additional data).
fn encode_header(header: &ChunkHeader) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(header)?)
}

/// Frame a header and a sealed body into the on-disk chunk layout.
fn frame(header_json: &[u8], sealed_body: &[u8]) -> Result<Vec<u8>> {
    let len = u32::try_from(header_json.len())
        .map_err(|_| ArchiveError::Invalid("chunk header too large".into()))?;
    let mut out = Vec::with_capacity(4 + header_json.len() + sealed_body.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(header_json);
    out.extend_from_slice(sealed_body);
    Ok(out)
}

/// A parsed chunk file, before its body is opened.
struct ParsedChunk {
    header: ChunkHeader,
    header_json: Vec<u8>,
    sealed_body: Vec<u8>,
}

/// Split a chunk file into its header and sealed body.
fn parse(bytes: &[u8]) -> Result<ParsedChunk> {
    if bytes.len() < 4 {
        return Err(ArchiveError::Invalid(
            "chunk shorter than its length prefix".into(),
        ));
    }
    let header_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if header_len == 0 || header_len > MAX_HEADER_LEN {
        return Err(ArchiveError::Invalid(format!(
            "chunk header length {header_len} is out of range"
        )));
    }
    let header_end = 4usize
        .checked_add(header_len)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| ArchiveError::Invalid("chunk header length past end of file".into()))?;
    let header_json = bytes[4..header_end].to_vec();
    let header: ChunkHeader = serde_json::from_slice(&header_json)?;
    let sealed_body = bytes[header_end..].to_vec();
    Ok(ParsedChunk {
        header,
        header_json,
        sealed_body,
    })
}

/// Read the plaintext header of a chunk file **without any key**. Retention and
/// chain inspection use this; opening the entries needs [`open_chunk`].
pub fn read_header(bytes: &[u8]) -> Result<ChunkHeader> {
    Ok(parse(bytes)?.header)
}

/// Open a chunk's entries with the archive's private key.
///
/// The sealed body opens only under the matching private key and with the
/// chunk's own header as additional data. A tampered header or body, or a body
/// moved into another chunk's slot, fails to authenticate — reported as
/// [`ChainBreak::FailedAuthentication`] against the chunk's own sequence.
pub fn open_chunk(
    recipient: &RecipientKeypair,
    bytes: &[u8],
) -> Result<(ChunkHeader, Vec<ScreenEntry>)> {
    let parsed = parse(bytes)?;
    let plain =
        wrap::open_sealed(recipient, &parsed.sealed_body, &parsed.header_json).map_err(|_| {
            ChainBreak::FailedAuthentication {
                seq: parsed.header.seq,
            }
        })?;
    let entries = decode_entries(&plain)?;
    Ok((parsed.header, entries))
}

/// Compress and JSON-encode an entry batch.
fn encode_entries(entries: &[ScreenEntry]) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(entries)?;
    let frame = zstd::bulk::compress(&json, ZSTD_LEVEL)
        .map_err(|e| ArchiveError::Invalid(format!("zstd compress: {e}")))?;
    let mut out = Vec::with_capacity(frame.len() + 4);
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&frame);
    Ok(out)
}

/// The inverse of [`encode_entries`], with a decompression-bomb guard.
fn decode_entries(packed: &[u8]) -> Result<Vec<ScreenEntry>> {
    if packed.len() < 4 {
        return Err(ArchiveError::Invalid(
            "entry batch missing length prefix".into(),
        ));
    }
    let declared = u32::from_le_bytes([packed[0], packed[1], packed[2], packed[3]]) as usize;
    if declared > MAX_UNCOMPRESSED_BYTES {
        return Err(ArchiveError::Invalid(format!(
            "entry batch declares {declared} bytes, over the guard"
        )));
    }
    let json = zstd::bulk::decompress(&packed[4..], declared)
        .map_err(|e| ArchiveError::Invalid(format!("zstd decompress: {e}")))?;
    Ok(serde_json::from_slice(&json)?)
}

/// A reference to a chunk the writer appended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkRef {
    /// The chunk's sequence number.
    pub seq: u64,
    /// The chunk file.
    pub path: PathBuf,
    /// The chunk's hash (the next chunk's `prev_hash`).
    pub hash: String,
}

/// The file name of the chunk with sequence number `seq`: a zero-padded,
/// lexically-sortable name so a directory listing is already in sequence order.
pub fn chunk_file_name(seq: u64) -> String {
    format!("{seq:020}.chunk")
}

/// The sequence number encoded in a chunk file name, or `None` for a name that
/// is not a chunk.
pub fn seq_of_file_name(name: &str) -> Option<u64> {
    name.strip_suffix(".chunk").and_then(|digits| digits.parse().ok())
}

/// Appends sealed chunks to an archive's `chunks/` directory holding **only the
/// archive public key** (SAA-AREQ4). It cannot open what it writes.
#[derive(Debug)]
pub struct ChunkWriter {
    archive_id: String,
    trust_mode: String,
    recipient: RecipientPublicKey,
    chunks_dir: PathBuf,
    next_seq: u64,
    prev_hash: String,
}

impl ChunkWriter {
    /// Build a writer for an archive, resuming the chain from whatever chunks
    /// are already present (the capture tool may restart). The current head is
    /// found from the highest existing sequence number and the hash of that
    /// file — both of which are public (the hash is over ciphertext), so no key
    /// is needed to resume.
    pub fn resume(
        archive_id: impl Into<String>,
        trust_mode: impl Into<String>,
        recipient: RecipientPublicKey,
        chunks_dir: impl Into<PathBuf>,
    ) -> Result<Self> {
        let chunks_dir = chunks_dir.into();
        std::fs::create_dir_all(&chunks_dir)?;
        let mut highest: Option<(u64, PathBuf)> = None;
        for entry in std::fs::read_dir(&chunks_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(seq) = seq_of_file_name(name) else {
                continue;
            };
            if highest.as_ref().is_none_or(|(h, _)| seq > *h) {
                highest = Some((seq, entry.path()));
            }
        }
        let (next_seq, prev_hash) = match highest {
            Some((seq, path)) => {
                let bytes = std::fs::read(&path)?;
                (seq + 1, chunk_hash(&bytes))
            }
            None => (0, genesis_hash()),
        };
        Ok(Self {
            archive_id: archive_id.into(),
            trust_mode: trust_mode.into(),
            recipient,
            chunks_dir,
            next_seq,
            prev_hash,
        })
    }

    /// The sequence number the next appended chunk will take.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Seal `entries` into the next chunk and write it, append-only.
    ///
    /// The chunk is written with `create_new`, so a sequence number is never
    /// overwritten. `start`/`end` are the time range of the batch (used by age
    /// retention); an empty batch is still a legal chunk.
    pub fn append(
        &mut self,
        entries: &[ScreenEntry],
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<ChunkRef> {
        let header = ChunkHeader {
            format_version: CHUNK_FORMAT_VERSION,
            archive_id: self.archive_id.clone(),
            trust_mode: self.trust_mode.clone(),
            seq: self.next_seq,
            start_time: start,
            end_time: end,
            prev_hash: self.prev_hash.clone(),
            entry_count: u32::try_from(entries.len())
                .map_err(|_| ArchiveError::Invalid("too many entries in one chunk".into()))?,
        };
        let header_json = encode_header(&header)?;
        let body_plain = encode_entries(entries)?;
        // The fresh-data-key-per-chunk envelope, sealed to the archive public
        // key, with the header as additional data.
        let sealed = wrap::seal_to_recipient(&self.recipient, &body_plain, &header_json)?;
        let bytes = frame(&header_json, &sealed)?;

        let path = self.chunks_dir.join(chunk_file_name(self.next_seq));
        write_new(&path, &bytes)?;

        let hash = chunk_hash(&bytes);
        let chunk_ref = ChunkRef {
            seq: self.next_seq,
            path,
            hash: hash.clone(),
        };
        self.next_seq += 1;
        self.prev_hash = hash;
        Ok(chunk_ref)
    }
}

/// Write `bytes` to a new file, failing if the path already exists (append-only
/// guarantee) and syncing before returning.
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

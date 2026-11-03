// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ingest sealed chunks after unlock, and retention (SDS16, Layer 3).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 3: storage" — "Until then
//! the chunks sit sealed in a spool, exactly like history written while locked"
//! and "Retention deletes whole chunks by age and size, then removes their
//! index rows." The sealed chunk files on disk **are** that spool; this module
//! is their drain-on-unlock, the exact counterpart of SDS4's
//! `ingest_spool::drain_and_apply` for the chat-history spool.
//!
//! Ingest walks the chunks in sequence order, verifying the forward hash chain
//! as it goes. A missing file, a reordered file, a broken link or a body that
//! fails to authenticate stops ingest at that point with a [`ChainBreak`], so
//! **nothing after the break is silently accepted** (SDS16).
//!
//! The ingest and retention cursors live in the index's `archive_meta` table:
//!
//! - `ingested_through` — the highest chunk sequence already in the index.
//! - `retained_from` — the lowest sequence that must still be present on disk
//!   (0 until retention evicts a prefix).
//! - `retained_anchor` — the `prev_hash` the chunk at `retained_from`
//!   legitimately carries, so chain verification has an anchor after the chunks
//!   it chained from were retired.

use chrono::Utc;
use std::path::{Path, PathBuf};

use crate::archive::{Archive, UnlockedArchive};
use crate::chunk::{self, genesis_hash};
use crate::error::{ArchiveError, ChainBreak, Result};
use crate::index::{RetentionPolicy, ScreenActivityIndex};

const K_INGESTED_THROUGH: &str = "ingested_through";
const K_RETAINED_FROM: &str = "retained_from";
const K_RETAINED_ANCHOR: &str = "retained_anchor";

/// What an ingest run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestReport {
    /// How many entries were newly inserted into the index.
    pub applied: usize,
    /// The highest chunk sequence now ingested, if any.
    pub ingested_through: Option<u64>,
}

/// What a retention sweep did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepReport {
    /// The chunk sequence numbers evicted (deleted from disk).
    pub evicted_chunks: Vec<u64>,
    /// How many index entries were removed with them.
    pub removed_entries: usize,
}

/// The present chunk files, as `(seq, path)` sorted ascending by sequence.
fn present_chunks(chunks_dir: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut chunks = Vec::new();
    if !chunks_dir.exists() {
        return Ok(chunks);
    }
    for entry in std::fs::read_dir(chunks_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(seq) = chunk::seq_of_file_name(name) {
            chunks.push((seq, entry.path()));
        }
    }
    chunks.sort_by_key(|(seq, _)| *seq);
    Ok(chunks)
}

async fn meta_u64(index: &ScreenActivityIndex, key: &str) -> Result<Option<u64>> {
    match index.meta_get(key).await? {
        Some(value) => value
            .parse::<u64>()
            .map(Some)
            .map_err(|e| ArchiveError::Malformed(format!("cursor {key}: {e}"))),
        None => Ok(None),
    }
}

/// Drain the archive's sealed chunks into the (already open) page-encrypted
/// `index`, verifying the chain as it goes.
///
/// `unlocked` holds the recipient key pair recovered by [`Archive::unlock`].
/// Already-ingested chunks are re-verified but not re-inserted (`insert_entry`
/// is idempotent on the entry id).
pub async fn ingest_pending(
    archive: &Archive,
    unlocked: &UnlockedArchive,
    index: &ScreenActivityIndex,
) -> Result<IngestReport> {
    let present = present_chunks(&archive.chunks_dir())?;
    let retained_from = meta_u64(index, K_RETAINED_FROM).await?.unwrap_or(0);
    let anchor = index.meta_get(K_RETAINED_ANCHOR).await?.unwrap_or_else(genesis_hash);
    let ingested_through = meta_u64(index, K_INGESTED_THROUGH).await?;

    let mut expected = retained_from;
    let mut prev = anchor;
    let mut applied = 0usize;
    let mut new_through = ingested_through;

    for (file_seq, path) in present.into_iter().filter(|(seq, _)| *seq >= retained_from) {
        if file_seq != expected {
            return Err(ChainBreak::MissingChunk {
                expected,
                found: file_seq,
            }
            .into());
        }
        let bytes = std::fs::read(&path)?;
        let header = chunk::read_header(&bytes)?;
        if header.seq != file_seq {
            return Err(ChainBreak::ReorderedChunk {
                file_seq,
                header_seq: header.seq,
            }
            .into());
        }
        if header.prev_hash != prev {
            return Err(ChainBreak::BrokenLink { seq: file_seq }.into());
        }
        // Opening authenticates the body against its header (AAD); a tamper
        // surfaces as ChainBreak::FailedAuthentication inside `open_chunk`.
        let (_header, entries) = chunk::open_chunk(&unlocked.recipient, &bytes)?;
        if ingested_through.is_none_or(|through| file_seq > through) {
            for entry in &entries {
                if index.insert_entry(entry, file_seq).await? {
                    applied += 1;
                }
            }
        }
        prev = chunk::chunk_hash(&bytes);
        expected += 1;
        new_through = Some(new_through.map_or(file_seq, |through| through.max(file_seq)));
    }

    if let Some(through) = new_through {
        index.meta_set(K_INGESTED_THROUGH, &through.to_string()).await?;
    }
    Ok(IngestReport {
        applied,
        ingested_through: new_through,
    })
}

/// Enforce `policy`: delete whole chunks by age and size (oldest first), then
/// remove their index rows.
///
/// Only chunks already ingested are evicted — retention never discards data the
/// index has not yet taken in. Eviction is a contiguous prefix of the sequence
/// (capture times increase with the sequence), so the retained range stays
/// contiguous and the chain anchor stays well defined.
pub async fn sweep(
    archive: &Archive,
    index: &ScreenActivityIndex,
    policy: RetentionPolicy,
) -> Result<SweepReport> {
    let Some(ingested_through) = meta_u64(index, K_INGESTED_THROUGH).await? else {
        // Nothing ingested yet; nothing may be evicted.
        return Ok(SweepReport {
            evicted_chunks: Vec::new(),
            removed_entries: 0,
        });
    };
    let retained_from = meta_u64(index, K_RETAINED_FROM).await?.unwrap_or(0);

    // Scan the present chunks once: their size and latest capture time.
    let present = present_chunks(&archive.chunks_dir())?;
    let mut scanned: Vec<ChunkScan> = Vec::new();
    for (seq, path) in &present {
        if *seq < retained_from {
            continue;
        }
        let bytes = std::fs::read(path)?;
        let header = chunk::read_header(&bytes)?;
        scanned.push(ChunkScan {
            seq: *seq,
            path: path.clone(),
            size: bytes.len() as u64,
            end_time_past_age: policy.max_age.is_some_and(|age| header.end_time < Utc::now() - age),
            hash: chunk::chunk_hash(&bytes),
            prev_hash: header.prev_hash,
        });
    }
    scanned.sort_by_key(|chunk| chunk.seq);

    let mut total: u64 = scanned.iter().map(|chunk| chunk.size).sum();
    let mut evicted: Vec<u64> = Vec::new();
    let mut last_evicted_hash: Option<String> = None;
    for chunk in &scanned {
        if chunk.seq > ingested_through {
            break; // never evict an un-ingested chunk
        }
        let over_size = policy.max_total_bytes.is_some_and(|budget| total > budget);
        if chunk.end_time_past_age || over_size {
            evicted.push(chunk.seq);
            total -= chunk.size;
            last_evicted_hash = Some(chunk.hash.clone());
        } else {
            break; // keep this chunk and everything after it
        }
    }

    if evicted.is_empty() {
        return Ok(SweepReport {
            evicted_chunks: evicted,
            removed_entries: 0,
        });
    }

    let new_retained_from = evicted.last().copied().unwrap() + 1;
    // The chain anchor for the next verification: the prev_hash of the chunk
    // now at the front, or — if everything was evicted — the hash of the last
    // evicted chunk (the value a future chunk would reference).
    let new_anchor = scanned
        .iter()
        .find(|chunk| chunk.seq == new_retained_from)
        .map(|chunk| chunk.prev_hash.clone())
        .or(last_evicted_hash)
        .unwrap_or_else(genesis_hash);

    let removed_entries = index.delete_by_chunk_seqs(&evicted).await?;
    for chunk in &scanned {
        if evicted.contains(&chunk.seq) {
            std::fs::remove_file(&chunk.path)?;
        }
    }
    index.meta_set(K_RETAINED_FROM, &new_retained_from.to_string()).await?;
    index.meta_set(K_RETAINED_ANCHOR, &new_anchor).await?;

    Ok(SweepReport {
        evicted_chunks: evicted,
        removed_entries,
    })
}

struct ChunkScan {
    seq: u64,
    path: PathBuf,
    size: u64,
    end_time_past_age: bool,
    hash: String,
    prev_hash: String,
}

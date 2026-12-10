// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Block writer for .ahr files with Brotli compression
//
// Accumulates records in memory and flushes them as compressed blocks
// when size or time thresholds are exceeded.

use crate::format::{AhrBlockHeader, BLOCK_HEADER_SIZE, Record};
use crate::private_fs::{create_owner_only, create_private_dir_all, open_owner_only};
use crate::tail_hint::{TailHint, file_identity, tail_hint_path};
use anyhow::{Context, Result};
use brotli::enc::BrotliEncoderParams;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, trace, warn};

/// Default Brotli quality level (q=4 for fast/compact balance)
const DEFAULT_BROTLI_QUALITY: u32 = 4;

/// Default maximum uncompressed block size (256 KiB)
const DEFAULT_MAX_BLOCK_SIZE: usize = 256 * 1024;

/// Default maximum time before flushing a block (250ms)
const DEFAULT_MAX_BLOCK_TIME: Duration = Duration::from_millis(250);

/// How many bytes a writer appends between two writes of its tail hint
/// (`crate::tail_hint`) while it stays open. It is also written on close, so
/// this bounds what a reopen after a crash scans, at one small write per MiB.
const TAIL_HINT_INTERVAL_BYTES: u64 = 1024 * 1024;

/// What opening a writer on an existing recording cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecoveryStats {
    /// Blocks decompressed and parsed to find where to append.
    pub blocks_decoded: u64,
    /// Whether the scan started from the recording's tail hint rather than
    /// from its first byte.
    pub from_hint: bool,
}

/// Configuration for the block writer
#[derive(Debug, Clone)]
pub struct WriterConfig {
    /// Brotli compression quality (0-11)
    pub brotli_quality: u32,
    /// Maximum uncompressed block size in bytes before flushing
    pub max_block_size: usize,
    /// Maximum time before flushing a block
    pub max_block_time: Duration,
    /// Whether to keep the recording's tail hint (`crate::tail_hint`), so a
    /// reopen decodes the last block instead of the whole recording. Off by
    /// default: a writer that never reopens a long recording gains nothing
    /// from the extra file. The hub's event writers turn it on.
    pub tail_hint: bool,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self {
            brotli_quality: DEFAULT_BROTLI_QUALITY,
            max_block_size: DEFAULT_MAX_BLOCK_SIZE,
            max_block_time: DEFAULT_MAX_BLOCK_TIME,
            tail_hint: false,
        }
    }
}

impl WriterConfig {
    pub fn with_brotli_quality(mut self, quality: u32) -> Self {
        self.brotli_quality = quality.min(11);
        self
    }

    pub fn with_max_block_size(mut self, size: usize) -> Self {
        self.max_block_size = size;
        self
    }

    pub fn with_max_block_time(mut self, duration: Duration) -> Self {
        self.max_block_time = duration;
        self
    }

    pub fn with_tail_hint(mut self, enabled: bool) -> Self {
        self.tail_hint = enabled;
        self
    }
}

/// Block writer for .ahr files
///
/// Accumulates records in memory and flushes them as independent Brotli-compressed
/// blocks to provide crash safety and bounded replay latency.
pub struct AhrWriter {
    /// Output file handle
    file: File,
    /// Configuration
    config: WriterConfig,
    /// Current accumulated records
    current_records: Vec<Record>,
    /// Current accumulated uncompressed size
    current_size: usize,
    /// Timestamp of the first record in current block
    current_start_ts: Option<u64>,
    /// Byte offset of the first record in current block
    current_start_byte_off: u64,
    /// Time when current block was started
    block_start_time: Instant,
    /// Global PTY byte offset (cumulative count of DATA bytes written)
    global_byte_off: u64,
    /// Whether this writer has been finalized
    finalized: bool,
    /// The recording's tail hint (`crate::tail_hint`).
    hint_path: PathBuf,
    /// Where the file ends, as far as this writer knows: every byte before
    /// it is a complete block this writer recovered or wrote. `None` once
    /// another writer appended (the end moved under it), because the file's
    /// PTY byte offset is then unknown here, and no more hints are written.
    known_end: Option<u64>,
    /// Where the last block before `known_end` starts.
    last_block_offset: Option<u64>,
    /// `known_end` when the hint was last written (or found valid).
    hinted_len: u64,
    /// What the open cost (`open_append`).
    recovery: RecoveryStats,
    /// Records written to the file in complete blocks by this writer.
    records_flushed: u64,
}

impl AhrWriter {
    /// [`Self::open_append`] when `append`, else [`Self::create`]: a runner that
    /// adopts a session continues its recording instead of starting another
    /// (`specs/Live-Upgrades.md` § Stop and resume, step 5).
    pub fn create_or_append<P: AsRef<Path>>(
        path: P,
        config: WriterConfig,
        append: bool,
    ) -> Result<Self> {
        if append {
            Self::open_append(path, config)
        } else {
            Self::create(path, config)
        }
    }

    /// Open an existing AHR file in append mode, or create a new one if
    /// it doesn't exist. New blocks are written after the existing
    /// content; the AHR format treats each block as independent so this
    /// preserves all prior records.
    ///
    /// Used by the M9 daemon-side aggregator to resume aggregation
    /// across daemon restarts without truncating the partial
    /// `events.ahr` left by the previous daemon process.
    ///
    /// The recording is owner-only (`crate::private_fs`): a new file is created
    /// `0600` in directories created `0700`, and an existing file is narrowed
    /// to its owner's bits, never widened.
    pub fn open_append<P: AsRef<Path>>(path: P, config: WriterConfig) -> Result<Self> {
        create_parent_dirs(path.as_ref())?;
        let (mut file, _created) =
            open_owner_only(path.as_ref(), true).context("Failed to open .ahr file for append")?;
        let hint_path = tail_hint_path(path.as_ref());
        let hint = config.tail_hint.then(|| TailHint::read(&hint_path)).flatten();
        let RecoveredTail {
            global_byte_off,
            discarded,
            end,
            last_block_offset,
            stats,
        } = recover_append_tail(&mut file, hint).with_context(|| {
            format!(
                "Failed to recover AHR append tail: {}",
                path.as_ref().display()
            )
        })?;
        if let Some((offset, len)) = discarded {
            warn!(
                path = ?path.as_ref(),
                offset,
                discarded_bytes = len,
                "Discarded a torn final AHR block left by a crash; appending after the complete blocks"
            );
        }
        file.seek(SeekFrom::End(0)).context("Failed to seek to AHR append position")?;
        debug!(
            path = ?path.as_ref(),
            brotli_quality = config.brotli_quality,
            max_block_size = config.max_block_size,
            blocks_decoded = stats.blocks_decoded,
            from_hint = stats.from_hint,
            "Opened AHR writer in append mode"
        );
        let mut writer = Self {
            file,
            config,
            current_records: Vec::new(),
            current_size: 0,
            current_start_ts: None,
            current_start_byte_off: global_byte_off,
            block_start_time: Instant::now(),
            global_byte_off,
            finalized: false,
            hint_path,
            known_end: Some(end),
            last_block_offset,
            hinted_len: if stats.from_hint && discarded.is_none() {
                hint.map_or(0, |hint| hint.verified_len)
            } else {
                0
            },
            recovery: stats,
            records_flushed: 0,
        };
        // A scan that went past the hint (or had none) leaves a hint for the
        // next open, so a recording that was never closed cleanly is scanned
        // in full at most once.
        writer.write_tail_hint();
        Ok(writer)
    }

    /// Create a new writer with the given file path and config.
    ///
    /// Creates parent directories if they don't exist. The recording is
    /// owner-only (`crate::private_fs`): a new file is created `0600` in
    /// directories created `0700`; a file that already exists is narrowed to
    /// its owner's bits and then truncated.
    pub fn create<P: AsRef<Path>>(path: P, config: WriterConfig) -> Result<Self> {
        // Parent directories are created when missing, so recording works in
        // clean environments (e.g., tests) where the recordings directory
        // structure hasn't been created yet.
        create_parent_dirs(path.as_ref())?;

        let file = create_owner_only(path.as_ref()).context("Failed to create .ahr file")?;

        debug!(
            path = ?path.as_ref(),
            brotli_quality = config.brotli_quality,
            max_block_size = config.max_block_size,
            "Created AHR writer"
        );

        // The truncated file may keep its inode: a hint left from its old
        // contents must not be offered to the next open.
        let hint_path = tail_hint_path(path.as_ref());
        TailHint::remove(&hint_path);

        Ok(Self {
            file,
            config,
            current_records: Vec::new(),
            current_size: 0,
            current_start_ts: None,
            current_start_byte_off: 0,
            block_start_time: Instant::now(),
            global_byte_off: 0,
            finalized: false,
            hint_path,
            known_end: Some(0),
            last_block_offset: None,
            hinted_len: 0,
            recovery: RecoveryStats::default(),
            records_flushed: 0,
        })
    }

    /// Append a record to the current block
    ///
    /// May trigger a block flush if size or time thresholds are exceeded.
    pub fn append_record(&mut self, record: Record) -> Result<()> {
        if self.finalized {
            anyhow::bail!("Cannot append to finalized writer");
        }

        // A block's time budget starts with its first record, not when the
        // writer was constructed or the previous block was flushed. Otherwise
        // a writer that sits idle before receiving data immediately flushes a
        // one-record block and defeats normal batching.
        if self.current_records.is_empty() {
            self.block_start_time = Instant::now();
        }

        // Update global byte offset for DATA records
        if let Record::Data(ref data) = record {
            self.global_byte_off += data.bytes.len() as u64;
        }

        // Track the first timestamp in this block
        if self.current_start_ts.is_none() {
            self.current_start_ts = Some(record.ts_ns());
        }

        // Estimate serialized size (conservative)
        let record_size = match &record {
            Record::Data(r) => 12 + 8 + 4 + r.bytes.len(),
            Record::Resize(_) => 12 + 4,
            Record::Input(r) => 12 + 4 + r.bytes.len(),
            Record::Mark(_) => 12 + 8,
            Record::Snapshot(r) => 12 + 8 + 8 + 4 + 4 + 2 + r.label.len(), // header + snapshot_id + anchor_byte + event indices + label_len + label bytes
            Record::AgentEvent(r) => 12 + 4 + 1 + 4 + r.payload.len(), // header + event_idx + kind_tag + payload_len + payload
            Record::SnapshotManifest(r) => 12 + 4 + r.json.len(),
            Record::SnapshotBlob(r) => {
                12 + 1 + 2 + 1 + 8 + 8 + r.algorithm.len() + r.hash.len() + r.bytes.len()
            }
            Record::SnapshotIndex(r) => {
                12 + 4 + r.entries.iter().map(|entry| 2 + 8 + 4 + entry.hash.len()).sum::<usize>()
            }
        };

        self.current_records.push(record);
        self.current_size += record_size;

        trace!(
            record_count = self.current_records.len(),
            current_size = self.current_size,
            "Appended record"
        );

        // Check if we should flush based on size or time
        let should_flush_size = self.current_size >= self.config.max_block_size;
        let should_flush_time = self.block_start_time.elapsed() >= self.config.max_block_time;

        if should_flush_size || should_flush_time {
            let reason = if should_flush_size { "size" } else { "time" };
            debug!(
                reason = reason,
                size = self.current_size,
                elapsed_ms = self.block_start_time.elapsed().as_millis(),
                "Flushing block"
            );
            self.flush_block(false)?;
        }

        Ok(())
    }

    /// Append a record and immediately flush/sync to disk
    ///
    /// This ensures the record is durably written before returning.
    /// Used for critical records like snapshots where synchronous writes are required.
    pub fn append_record_sync(&mut self, record: Record) -> Result<()> {
        // Append the record (this may trigger a normal flush, but we want to force it)
        self.append_record(record)?;

        // Force flush any pending records
        if !self.current_records.is_empty() {
            self.flush_block(false)?;
        }

        // Sync to ensure data is written to disk
        self.file.sync_all().context("Failed to sync AHR file")?;

        Ok(())
    }

    /// Append one record in its own flushed block and return the block's file offset.
    ///
    /// Snapshot payload export uses this to build a stable `SNAPSHOT_INDEX`
    /// without changing the normal streaming recorder's buffering behaviour.
    pub fn append_record_sync_with_location(&mut self, record: Record) -> Result<u64> {
        if !self.current_records.is_empty() {
            self.flush_block(false)?;
        }
        // `flush_block` appends at the current end, which is where this block starts.
        let offset = self.file.seek(SeekFrom::End(0)).context("Failed to query AHR file offset")?;
        self.append_record(record)?;
        self.flush_block(false)?;
        self.file.sync_all().context("Failed to sync AHR file")?;
        Ok(offset)
    }

    /// Flush the current buffered records to disk without finalizing.
    ///
    /// This is useful when you want to ensure events are persisted but
    /// the session is still active and more events may follow.
    pub fn flush_current_block(&mut self) -> Result<()> {
        self.flush_block(false)
    }

    /// Flush a pending block once its configured time budget has elapsed.
    ///
    /// [`append_record`](Self::append_record) performs the same check while data
    /// is flowing, but an agent can paint one final small frame and then wait for
    /// input indefinitely. Event loops must call this method from a timer so live
    /// AHR readers and crash recovery observe that idle tail within
    /// [`WriterConfig::max_block_time`].
    pub fn flush_if_due(&mut self) -> Result<bool> {
        self.flush_if_due_at(Instant::now())
    }

    /// Return the deadline of the current pending block.
    ///
    /// Recorder event loops should sleep until this deadline rather than use a
    /// periodic interval anchored when the recorder was constructed. A periodic
    /// interval can check just before a newly-started block becomes due and then
    /// leave that block buffered for almost two full time budgets.
    pub fn pending_flush_deadline(&self) -> Option<Instant> {
        (!self.current_records.is_empty())
            .then(|| self.block_start_time.checked_add(self.config.max_block_time))
            .flatten()
    }

    fn flush_if_due_at(&mut self, now: Instant) -> Result<bool> {
        if self.current_records.is_empty()
            || now.saturating_duration_since(self.block_start_time) < self.config.max_block_time
        {
            return Ok(false);
        }
        self.flush_block(false)?;
        Ok(true)
    }

    /// Return the configured maximum age of a pending block.
    pub fn max_block_time(&self) -> Duration {
        self.config.max_block_time
    }

    /// Flush the current block to disk
    ///
    /// If `is_final` is true, marks the block as the last in the stream.
    fn flush_block(&mut self, is_final: bool) -> Result<()> {
        if self.current_records.is_empty() {
            return Ok(());
        }

        // Serialize all records to a buffer
        let mut uncompressed = Vec::with_capacity(self.current_size);
        for record in &self.current_records {
            record.write_to(&mut uncompressed).context("Failed to serialize record")?;
        }

        let uncompressed_len = uncompressed.len();

        // Compress with Brotli
        let mut compressed = Vec::new();
        let params = BrotliEncoderParams {
            quality: self.config.brotli_quality as i32,
            ..Default::default()
        };

        brotli::BrotliCompress(&mut &uncompressed[..], &mut compressed, &params)
            .context("Brotli compression failed")?;

        let compressed_len = compressed.len();

        // Build and write block header
        let mut header =
            AhrBlockHeader::new(self.current_start_ts.unwrap(), self.current_start_byte_off);
        header.uncompressed_len = uncompressed_len as u32;
        header.compressed_len = compressed_len as u32;
        header.record_count = self.current_records.len() as u32;
        header.set_last_block(is_final);

        let mut block = Vec::with_capacity(compressed_len + 64);
        header.write_to(&mut block).context("Failed to write block header")?;
        block.extend_from_slice(&compressed);

        // The file is append-only, but another writer may have appended since
        // this one last wrote (the daemon's aggregator and REST server each
        // hold a writer for a session's events file, serialized by a lock).
        // Write at the current end, as one write, never at a cached position.
        let block_offset = self
            .file
            .seek(SeekFrom::End(0))
            .context("Failed to seek to AHR append position")?;
        if self.known_end != Some(block_offset) {
            // Another writer appended since this one last wrote: the file's
            // PTY byte offset is no longer this writer's, so it stops
            // writing tail hints (the last one stays a valid checkpoint).
            self.known_end = None;
            self.last_block_offset = None;
        }
        self.file.write_all(&block).context("Failed to write AHR block")?;
        if self.known_end.is_some() {
            self.known_end = Some(block_offset + block.len() as u64);
            self.last_block_offset = Some(block_offset);
        }

        debug!(
            record_count = header.record_count,
            uncompressed_len = uncompressed_len,
            compressed_len = compressed_len,
            ratio = (compressed_len as f64 / uncompressed_len as f64),
            is_final = is_final,
            "Flushed block"
        );

        self.records_flushed += u64::from(header.record_count);

        // Reset state for next block
        self.current_start_byte_off = self.global_byte_off;
        self.current_records.clear();
        self.current_size = 0;
        self.current_start_ts = None;
        self.block_start_time = Instant::now();

        if self
            .known_end
            .is_some_and(|end| end.saturating_sub(self.hinted_len) >= TAIL_HINT_INTERVAL_BYTES)
        {
            self.write_tail_hint();
        }

        Ok(())
    }

    /// Record where the verified prefix ends in the tail hint, when this
    /// writer knows (`known_end`) and has buffered nothing: then
    /// `global_byte_off` is the PTY byte offset after the file's last block.
    fn write_tail_hint(&mut self) {
        if !self.config.tail_hint {
            return;
        }
        let (Some(end), Some(last_block_offset)) = (self.known_end, self.last_block_offset) else {
            return;
        };
        if !self.current_records.is_empty() || end == self.hinted_len {
            return;
        }
        let Ok(identity) = file_identity(&self.file) else {
            return;
        };
        TailHint {
            identity,
            verified_len: end,
            last_block_offset,
            global_byte_off: self.global_byte_off,
        }
        .write(&self.hint_path);
        self.hinted_len = end;
    }

    /// Finalize the writer, flushing any remaining data and marking the last block
    pub fn finalize(mut self) -> Result<()> {
        if self.finalized {
            return Ok(());
        }

        self.flush_block(true)?;
        self.file.sync_all().context("Failed to sync file")?;
        self.write_tail_hint();
        self.finalized = true;

        debug!("Finalized AHR writer");
        Ok(())
    }

    /// Get the current global byte offset
    pub fn global_byte_off(&self) -> u64 {
        self.global_byte_off
    }

    /// How many records this writer has written to its file in complete
    /// blocks. A caller that appends a batch and flushes compares it before
    /// and after to learn how many of the batch reached the file, even when
    /// a flush failed part-way.
    pub fn records_flushed(&self) -> u64 {
        self.records_flushed
    }

    /// What opening this writer cost: how many blocks the append-tail
    /// recovery decoded, and whether it started from the tail hint.
    pub fn recovery_stats(&self) -> RecoveryStats {
        self.recovery
    }

    /// Get the current uncompressed bytes buffered in the pending AHR block.
    pub fn pending_uncompressed_size(&self) -> usize {
        self.current_size
    }
}

/// Create the missing parent directories of `path` owner-only
/// ([`create_private_dir_all`]). Directories that exist are left as they are.
fn create_parent_dirs(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            create_private_dir_all(parent).with_context(|| {
                format!("Failed to create parent directory: {}", parent.display())
            })?;
        }
    }
    Ok(())
}

/// Bytes a block header occupies on disk. `AhrBlockHeader::header_len`
/// records the aligned C structure size (`BLOCK_HEADER_SIZE`, 48), while the
/// field-by-field wire encoding is 44 bytes; see `recover_append_tail`.
const BLOCK_HEADER_WIRE_SIZE: u64 = 44;

/// What [`recover_append_tail`] found at the end of an existing recording.
struct RecoveredTail {
    /// The PTY byte offset after the last complete block.
    global_byte_off: u64,
    /// The torn final block it discarded, if any: its offset and length.
    discarded: Option<(u64, u64)>,
    /// Where the complete blocks end (the file's length after recovery).
    end: u64,
    /// Where the last complete block starts, if there is one.
    last_block_offset: Option<u64>,
    /// What the recovery cost.
    stats: RecoveryStats,
}

/// One block of an existing recording, as [`scan_block`] found it.
enum BlockScan {
    /// A complete, valid block ending at `end`, with `data_bytes` PTY bytes.
    Complete { end: u64, data_bytes: u64 },
    /// The file ends before the block's header or payload does.
    Incomplete,
    /// The block is present but does not validate. `extent_end` is where it
    /// ends by its own header, or where its header would end when the header
    /// itself is unreadable.
    Damaged {
        error: anyhow::Error,
        extent_end: u64,
    },
}

/// Validate the existing stream before appending and discard only a crash's
/// torn final block (`specs/ah-agent-record.md` § 5.1, "Crash safety": "A
/// truncated final block is detectable and ignorable").
///
/// A crash leaves the final block torn in one of two ways: the file ends
/// before the block does (the write did not finish), or the file is as long
/// as the write but its last bytes read back as zeros (a power loss after the
/// file system committed the new length and before it wrote the data — ext4
/// does this with delayed allocation). The second is recognized only when the
/// damaged block is followed by nothing but zero bytes and the zero run starts
/// inside that block: no block starts with a zero byte (its magic is `AHRC`),
/// so a zero run reaching the end of the file cannot hide a complete block.
///
/// Any other damage — bad magic or lengths, a decompression error, a malformed
/// record or a record-count mismatch, with non-zero data after it — remains a
/// hard error, so genuine corruption is never silently skipped.
///
/// With a `hint` (`crate::tail_hint`) that checks out against the file, the
/// scan starts where the hint's verified prefix ends: after a clean close
/// that decodes only the hint's last block, instead of every block. The hint
/// checks out when it names this file (identity), the file is at least as
/// long as its prefix, and the block it names as the last one is complete and
/// ends exactly where the prefix does. Anything else scans from the start.
fn recover_append_tail(file: &mut File, hint: Option<TailHint>) -> Result<RecoveredTail> {
    let file_len = file.metadata().context("Failed to stat AHR file")?.len();
    let mut position = 0u64;
    let mut global_byte_off = 0u64;
    let mut discarded = None;
    let mut last_block_offset = None;
    let mut stats = RecoveryStats::default();

    if let Some(hint) = hint {
        if hint_checks_out(file, &hint, file_len, &mut stats)? {
            position = hint.verified_len;
            global_byte_off = hint.global_byte_off;
            last_block_offset = Some(hint.last_block_offset);
            stats.from_hint = true;
        } else {
            debug!(
                ?hint,
                file_len, "AHR tail hint does not match the recording; scanning it whole"
            );
        }
    }

    while position < file_len {
        let scanned = scan_block(file, position, file_len)?;
        stats.blocks_decoded += 1;
        match scanned {
            BlockScan::Complete { end, data_bytes } => {
                global_byte_off = global_byte_off
                    .checked_add(data_bytes)
                    .context("AHR PTY byte offset overflow")?;
                last_block_offset = Some(position);
                position = end;
            }
            BlockScan::Incomplete => {
                file.set_len(position).context("Failed to truncate incomplete AHR block")?;
                discarded = Some((position, file_len - position));
                break;
            }
            BlockScan::Damaged { error, extent_end } => {
                let zero_run_start = trailing_zero_run_start(file, position, file_len)?;
                if zero_run_start >= extent_end.min(file_len) {
                    return Err(error);
                }
                file.set_len(position).context("Failed to truncate zero-filled AHR block")?;
                discarded = Some((position, file_len - position));
                break;
            }
        }
    }

    Ok(RecoveredTail {
        global_byte_off,
        discarded,
        end: position,
        last_block_offset,
        stats,
    })
}

/// Whether `hint` describes a prefix of `file`: see [`recover_append_tail`].
fn hint_checks_out(
    file: &mut File,
    hint: &TailHint,
    file_len: u64,
    stats: &mut RecoveryStats,
) -> Result<bool> {
    if hint.verified_len > file_len {
        return Ok(false);
    }
    #[cfg(unix)]
    if file_identity(file).context("Failed to identify AHR file")? != hint.identity {
        return Ok(false);
    }
    let scanned = scan_block(file, hint.last_block_offset, file_len)?;
    stats.blocks_decoded += 1;
    Ok(matches!(scanned, BlockScan::Complete { end, .. } if end == hint.verified_len))
}

/// Read and validate the block at `position` of a file `file_len` bytes long.
/// Only an I/O failure that is not about the block's contents is an `Err`.
fn scan_block(file: &mut File, position: u64, file_len: u64) -> Result<BlockScan> {
    let header_extent_end = position.saturating_add(BLOCK_HEADER_WIRE_SIZE);
    if file_len - position < BLOCK_HEADER_SIZE as u64 {
        return Ok(BlockScan::Incomplete);
    }
    let damaged_header = |error| BlockScan::Damaged {
        error,
        extent_end: header_extent_end,
    };

    file.seek(SeekFrom::Start(position))
        .context("Failed to seek to AHR block header")?;
    let header = match AhrBlockHeader::read_from(&mut *file) {
        Ok(header) => header,
        Err(err) => {
            return Ok(damaged_header(anyhow::Error::new(err).context(format!(
                "Failed to read AHR block header at offset {position}"
            ))));
        }
    };
    if header.header_len as usize != BLOCK_HEADER_SIZE {
        return Ok(damaged_header(anyhow::anyhow!(
            "Invalid AHR block header length {} at offset {position}",
            header.header_len
        )));
    }

    // Follow the field decoder's actual cursor rather than recomputing the
    // payload position from `header_len`. Version 1 records the aligned C
    // structure size (48 bytes) in that field, while its established
    // field-by-field wire encoding occupies 44 bytes. Normal readers have
    // always consumed the payload from the decoder cursor.
    let payload_start =
        file.stream_position().context("Failed to query AHR block payload position")?;
    let payload_end = payload_start
        .checked_add(u64::from(header.compressed_len))
        .context("AHR compressed block length overflow")?;
    if payload_end > file_len {
        return Ok(BlockScan::Incomplete);
    }
    let damaged = |error| BlockScan::Damaged {
        error,
        extent_end: payload_end,
    };

    let mut compressed = vec![0u8; header.compressed_len as usize];
    file.read_exact(&mut compressed).context("Failed to read AHR block payload")?;
    let mut decompressed = Vec::with_capacity(header.uncompressed_len as usize);
    let mut decoder = brotli::Decompressor::new(&compressed[..], 4096);
    if let Err(err) = decoder.read_to_end(&mut decompressed) {
        return Ok(damaged(anyhow::Error::new(err).context(format!(
            "Failed to decompress AHR block at offset {position}"
        ))));
    }
    if decompressed.len() != header.uncompressed_len as usize {
        return Ok(damaged(anyhow::anyhow!(
            "AHR block at offset {position} has {} decompressed bytes, expected {}",
            decompressed.len(),
            header.uncompressed_len
        )));
    }

    let mut cursor = 0usize;
    let mut record_count = 0u32;
    let mut data_bytes = 0u64;
    while cursor < decompressed.len() {
        let (record, consumed) = match Record::parse_from_bytes(&decompressed[cursor..]) {
            Ok(parsed) => parsed,
            Err(err) => {
                return Ok(damaged(anyhow::Error::new(err).context(format!(
                    "Failed to parse AHR record at offset {position}"
                ))));
            }
        };
        if consumed == 0 {
            return Ok(damaged(anyhow::anyhow!(
                "AHR record parser consumed zero bytes at offset {position}"
            )));
        }
        if let Record::Data(data) = record {
            data_bytes = data_bytes
                .checked_add(data.bytes.len() as u64)
                .context("AHR PTY byte offset overflow")?;
        }
        cursor += consumed;
        record_count = record_count.checked_add(1).context("AHR record count overflow")?;
    }
    if record_count != header.record_count {
        return Ok(damaged(anyhow::anyhow!(
            "AHR block at offset {position} contains {record_count} records, expected {}",
            header.record_count
        )));
    }
    Ok(BlockScan::Complete {
        end: payload_end,
        data_bytes,
    })
}

/// Where the run of zero bytes that ends the file starts, looking no earlier
/// than `floor`: `file_len` when the last byte is not zero.
fn trailing_zero_run_start(file: &mut File, floor: u64, file_len: u64) -> Result<u64> {
    const CHUNK: u64 = 64 * 1024;
    let mut buffer = vec![0u8; CHUNK as usize];
    let mut end = file_len;
    while end > floor {
        let start = end.saturating_sub(CHUNK).max(floor);
        let chunk = &mut buffer[..(end - start) as usize];
        file.seek(SeekFrom::Start(start)).context("Failed to seek in AHR tail")?;
        file.read_exact(chunk).context("Failed to read AHR tail")?;
        if let Some(last_non_zero) = chunk.iter().rposition(|&byte| byte != 0) {
            return Ok(start + last_non_zero as u64 + 1);
        }
        end = start;
    }
    Ok(floor)
}

impl Drop for AhrWriter {
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if !self.finalized {
            // Best-effort flush on drop
            if let Err(e) = self.flush_block(true) {
                eprintln!("Warning: Failed to flush AHR writer on drop: {}", e);
            }
            if let Err(e) = self.file.sync_all() {
                eprintln!("Warning: Failed to sync AHR file on drop: {}", e);
            } else {
                // After the sync: the hint never describes bytes that a power
                // loss could still take back.
                self.write_tail_hint();
            }
        }
    }
}

/// Get the current system time as nanoseconds since UNIX epoch
pub fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("System time before UNIX epoch")
        .as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{RecData, RecResize};
    use crate::reader::AhrReader;
    use std::fs::OpenOptions;
    use tempfile::NamedTempFile;

    fn unique_test_log(test_name: &str) -> Result<(std::fs::File, std::path::PathBuf)> {
        let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/ahr-writer");
        std::fs::create_dir_all(&directory)?;
        let temporary = tempfile::Builder::new()
            .prefix(&format!("{test_name}-"))
            .suffix(".log")
            .tempfile_in(directory)?;
        let (file, path) = temporary.keep()?;
        Ok((file, path))
    }

    /// Verifies AhrWriter creates files and writes records successfully.
    #[test]
    fn test_writer_basic() -> Result<()> {
        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();

        let config = WriterConfig::default();
        let mut writer = AhrWriter::create(&path, config)?;

        // Write some records
        let ts = now_ns();
        writer.append_record(Record::Data(RecData::new(ts, 0, b"Hello, world!".to_vec())))?;
        writer.append_record(Record::Resize(RecResize::new(ts + 1000, 80, 24)))?;

        writer.finalize()?;

        // Verify file was created and has content
        let metadata = std::fs::metadata(&path)?;
        assert!(metadata.len() > 0);

        Ok(())
    }

    /// Verifies AhrWriter flushes multiple blocks when data exceeds block size.
    #[test]
    fn test_writer_large_block() -> Result<()> {
        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();

        // Small block size to force flushing
        let config = WriterConfig::default().with_max_block_size(1024);
        let mut writer = AhrWriter::create(&path, config)?;

        let ts = now_ns();

        // Write enough data to trigger multiple blocks
        for i in 0..100 {
            let data = format!("Record number {} with some padding text", i);
            writer.append_record(Record::Data(RecData::new(
                ts + i * 1000,
                writer.global_byte_off(),
                data.into_bytes(),
            )))?;
        }

        writer.finalize()?;

        let metadata = std::fs::metadata(&path)?;
        assert!(metadata.len() > 0);

        Ok(())
    }

    /// Verifies AhrWriter tracks global byte offset correctly across writes.
    #[test]
    fn test_writer_byte_offset_tracking() -> Result<()> {
        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();

        let config = WriterConfig::default();
        let mut writer = AhrWriter::create(&path, config)?;

        let ts = now_ns();

        // Write some data and verify byte offset tracking
        assert_eq!(writer.global_byte_off(), 0);

        writer.append_record(Record::Data(RecData::new(ts, 0, b"hello".to_vec())))?;
        assert_eq!(writer.global_byte_off(), 5);

        writer.append_record(Record::Data(RecData::new(ts + 1000, 5, b" world".to_vec())))?;
        assert_eq!(writer.global_byte_off(), 11);

        writer.finalize()?;

        Ok(())
    }

    /// A small idle tail must become readable without finalizing the recording
    /// or waiting for another PTY event to trigger append-time flushing.
    #[test]
    fn idle_pending_block_flushes_when_time_budget_expires() -> Result<()> {
        let (mut log, log_path) =
            unique_test_log("idle-pending-block-flushes-when-time-budget-expires")?;
        writeln!(
            log,
            "test=idle_pending_block_flushes_when_time_budget_expires"
        )?;
        let log_hint = || {
            let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", log_path.display())
        };

        let output = NamedTempFile::new()?;
        let path = output.path().to_path_buf();
        let budget = Duration::from_millis(250);
        let mut writer = AhrWriter::create(
            &path,
            WriterConfig::default()
                .with_max_block_size(1024 * 1024)
                .with_max_block_time(budget),
        )?;
        writer.append_record(Record::Data(RecData::new(
            now_ns(),
            0,
            b"idle final frame".to_vec(),
        )))?;
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() == 0,
            "fixture block flushed before its budget elapsed; {}",
            log_hint()
        );

        let due_at = writer.block_start_time + budget;
        anyhow::ensure!(
            writer.flush_if_due_at(due_at)?,
            "due idle block was not flushed; {}",
            log_hint()
        );
        let events = AhrReader::new(&path)?.read_all_events()?;
        writeln!(
            log,
            "ahr={} bytes={} events={}",
            path.display(),
            std::fs::metadata(&path)?.len(),
            events.len()
        )?;
        anyhow::ensure!(
            events.len() == 1,
            "live reader did not observe the due idle block: {events:?}; {}",
            log_hint()
        );
        writeln!(log, "result=ok")?;
        Ok(())
    }

    /// Writer idle time before the first record is not part of that record's
    /// block age. The first append must remain buffered until its own budget
    /// expires.
    #[test]
    fn first_record_after_writer_idle_gets_full_block_budget() -> Result<()> {
        let (mut log, log_path) =
            unique_test_log("first-record-after-writer-idle-gets-full-block-budget")?;
        writeln!(
            log,
            "test=first_record_after_writer_idle_gets_full_block_budget"
        )?;
        let log_hint = || {
            let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", log_path.display())
        };

        let output = NamedTempFile::new()?;
        let path = output.path().to_path_buf();
        let budget = Duration::from_millis(250);
        let mut writer = AhrWriter::create(
            &path,
            WriterConfig::default()
                .with_max_block_size(1024 * 1024)
                .with_max_block_time(budget),
        )?;
        writer.block_start_time = Instant::now() - budget;
        writer.append_record(Record::Data(RecData::new(
            now_ns(),
            0,
            b"first frame after idle".to_vec(),
        )))?;

        anyhow::ensure!(
            writer.pending_uncompressed_size() > 0,
            "first record was flushed using writer idle time; {}",
            log_hint()
        );
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() == 0,
            "first record reached disk before its block budget elapsed; {}",
            log_hint()
        );
        writer.finalize()?;
        writeln!(log, "result=ok")?;
        Ok(())
    }

    /// A block that starts just after a recorder-wide periodic tick must expose
    /// its own deadline instead of waiting for the following periodic tick.
    #[test]
    fn pending_block_deadline_is_anchored_to_first_record() -> Result<()> {
        let (mut log, log_path) =
            unique_test_log("pending-block-deadline-is-anchored-to-first-record")?;
        writeln!(
            log,
            "test=pending_block_deadline_is_anchored_to_first_record"
        )?;
        let log_hint = || {
            let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", log_path.display())
        };

        let output = NamedTempFile::new()?;
        let budget = Duration::from_millis(250);
        let mut writer = AhrWriter::create(
            output.path(),
            WriterConfig::default()
                .with_max_block_size(1024 * 1024)
                .with_max_block_time(budget),
        )?;
        writer.append_record(Record::Data(RecData::new(
            now_ns(),
            0,
            b"frame after periodic tick".to_vec(),
        )))?;

        let periodic_anchor = Instant::now();
        let previous_periodic_tick = periodic_anchor + budget;
        let block_started = previous_periodic_tick + Duration::from_millis(1);
        writer.block_start_time = block_started;
        let deadline = writer.pending_flush_deadline().ok_or_else(|| {
            anyhow::anyhow!("pending block has no flush deadline; {}", log_hint())
        })?;
        let next_periodic_tick = periodic_anchor + budget * 2;
        let following_periodic_tick = periodic_anchor + budget * 3;
        writeln!(
            log,
            "block_after_previous_tick={} deadline_after_next_tick={} deadline_before_following_tick={}",
            block_started > previous_periodic_tick,
            deadline > next_periodic_tick,
            deadline < following_periodic_tick
        )?;

        anyhow::ensure!(
            block_started > previous_periodic_tick && block_started < next_periodic_tick,
            "fixture block did not start between periodic ticks; {}",
            log_hint()
        );
        anyhow::ensure!(
            deadline == block_started + budget,
            "deadline was not anchored to the first record; {}",
            log_hint()
        );
        anyhow::ensure!(
            deadline > next_periodic_tick && deadline < following_periodic_tick,
            "fixture must cover the interval phase race; {}",
            log_hint()
        );
        writeln!(log, "result=ok")?;
        Ok(())
    }

    /// A crash after the header write must be recoverable without poisoning
    /// the next block or resetting its PTY-byte offset domain.
    #[test]
    fn append_recovers_incomplete_tail_and_preserves_offsets() -> Result<()> {
        let (mut log, log_path) =
            unique_test_log("append-recovers-incomplete-tail-and-preserves-offsets")?;
        writeln!(
            log,
            "test=append_recovers_incomplete_tail_and_preserves_offsets"
        )?;
        let log_hint = || {
            let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", log_path.display())
        };

        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();
        let mut writer = AhrWriter::create(&path, WriterConfig::default())?;
        writer.append_record(Record::Data(RecData::new(
            now_ns(),
            0,
            b"before crash".to_vec(),
        )))?;
        writer.flush_current_block()?;
        drop(writer);
        let complete_len = std::fs::metadata(&path)?.len();

        {
            let mut file = OpenOptions::new().append(true).open(&path)?;
            file.write_all(&[0x41, 0x48, 0x52])?;
        }
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() == complete_len + 3,
            "fixture did not append its partial header; {}",
            log_hint()
        );

        // The torn tail is reported, not dropped silently: recovery on a copy
        // names the discarded block's offset and length (the WARN's fields).
        let report = recover_copy(&path)?;
        anyhow::ensure!(
            report.discarded == Some((complete_len, 3)),
            "recovery reported discarding {:?}, expected Some(({complete_len}, 3)); {}",
            report.discarded,
            log_hint()
        );

        let mut resumed = AhrWriter::open_append(&path, WriterConfig::default())?;
        writeln!(
            log,
            "complete_len={complete_len} recovered_len={} recovered_offset={}",
            std::fs::metadata(&path)?.len(),
            resumed.global_byte_off()
        )?;
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() == complete_len,
            "recovery did not truncate exactly the incomplete tail; {}",
            log_hint()
        );
        anyhow::ensure!(
            resumed.global_byte_off() == b"before crash".len() as u64,
            "recovery reset the PTY byte offset to {}; {}",
            resumed.global_byte_off(),
            log_hint()
        );
        resumed.append_record(Record::Data(RecData::new(
            now_ns(),
            resumed.global_byte_off(),
            b"after recovery".to_vec(),
        )))?;
        resumed.finalize()?;

        let mut reader = AhrReader::new(&path)?;
        let records = reader.read_all_records()?;
        let data = records
            .into_iter()
            .filter_map(|record| match record {
                Record::Data(data) => Some(data),
                _ => None,
            })
            .collect::<Vec<_>>();
        anyhow::ensure!(
            data.len() == 2,
            "recovery replayed {data:?}; {}",
            log_hint()
        );
        anyhow::ensure!(
            data[0].start_byte_off == 0 && data[0].bytes == b"before crash",
            "first recovered DATA record changed: {:?}; {}",
            data[0],
            log_hint()
        );
        anyhow::ensure!(
            data[1].start_byte_off == b"before crash".len() as u64
                && data[1].bytes == b"after recovery",
            "appended DATA record did not continue the stream: {:?}; {}",
            data[1],
            log_hint()
        );
        writeln!(log, "result=ok")?;
        Ok(())
    }

    /// A recording of `blocks` complete one-record blocks, as the server's
    /// append path writes them, and the length of those complete blocks.
    fn complete_blocks_fixture(path: &Path, blocks: &[&[u8]]) -> Result<u64> {
        let mut writer = AhrWriter::create(path, WriterConfig::default())?;
        for bytes in blocks {
            writer.append_record(Record::Data(RecData::new(
                now_ns(),
                writer.global_byte_off(),
                bytes.to_vec(),
            )))?;
            writer.flush_current_block()?;
        }
        drop(writer);
        Ok(std::fs::metadata(path)?.len())
    }

    /// A recording of two complete one-record blocks, and the offset where the
    /// second starts and the file's length. The second block is appended to
    /// the same file rather than measured from a separate one-block fixture:
    /// a block's compressed length depends on its `now_ns()` timestamps, so
    /// two fixtures' first blocks need not be the same length.
    fn two_blocks_fixture(path: &Path, first: &[u8], second: &[u8]) -> Result<(u64, u64)> {
        let first_len = complete_blocks_fixture(path, &[first])?;
        let mut writer = AhrWriter::open_append(path, WriterConfig::default())?;
        writer.append_record(Record::Data(RecData::new(
            now_ns(),
            writer.global_byte_off(),
            second.to_vec(),
        )))?;
        writer.flush_current_block()?;
        drop(writer);
        Ok((first_len, std::fs::metadata(path)?.len()))
    }

    /// Open `path` for append, write one more DATA record, and return every
    /// DATA payload the recording then replays.
    fn append_after_recovery(path: &Path) -> Result<Vec<Vec<u8>>> {
        let mut resumed = AhrWriter::open_append(path, WriterConfig::default())?;
        resumed.append_record(Record::Data(RecData::new(
            now_ns(),
            resumed.global_byte_off(),
            b"after recovery".to_vec(),
        )))?;
        resumed.finalize()?;
        Ok(AhrReader::new(path)?
            .read_all_records()?
            .into_iter()
            .filter_map(|record| match record {
                Record::Data(data) => Some(data.bytes),
                _ => None,
            })
            .collect())
    }

    /// Run [`recover_append_tail`] on a copy of `path`, leaving `path` itself
    /// untouched, and return what it reported along with the copy's new length.
    /// The report carries the same offset and length the WARN in `open_append`
    /// logs, so asserting it pins that the discarded bytes are announced.
    fn recover_copy(path: &Path) -> Result<RecoveredTailReport> {
        let copy = NamedTempFile::new()?;
        std::fs::copy(path, copy.path())?;
        let mut file = OpenOptions::new().read(true).write(true).open(copy.path())?;
        let tail = recover_append_tail(&mut file, None)?;
        Ok(RecoveredTailReport {
            discarded: tail.discarded,
            recovered_len: std::fs::metadata(copy.path())?.len(),
        })
    }

    struct RecoveredTailReport {
        discarded: Option<(u64, u64)>,
        recovered_len: u64,
    }

    /// A power loss while blocks are being appended can leave the file longer
    /// than the data that reached the disk: ext4 commits the new length, and
    /// the unwritten bytes read back as zeros. That is a crash-truncated final
    /// block (`specs/ah-agent-record.md` § 5.1, "Crash safety"), so appending
    /// discards it and continues after the complete blocks.
    ///
    /// Observed on a hub after a power loss: 13 recordings ended in 203 to
    /// 1,310 zero bytes, and `open_append` refused each with `Invalid AHR
    /// magic: expected 0x43524841, got 0x00000000`, so every later append of
    /// those sessions failed.
    #[test]
    fn append_truncates_a_zero_filled_crash_tail() -> Result<()> {
        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();
        let complete_len = complete_blocks_fixture(&path, &[b"first", b"second"])?;
        // Longer than a block header, as on the hub, so the reader finds a
        // whole "header" of zeros rather than a short tail.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)?
            .set_len(complete_len + 620)?;

        let resumed = AhrWriter::open_append(&path, WriterConfig::default())
            .map_err(|err| anyhow::anyhow!("open_append refused a zero-filled tail: {err:#}"))?;
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() == complete_len,
            "recovery left {} bytes, expected the {complete_len} bytes of complete blocks",
            std::fs::metadata(&path)?.len()
        );
        anyhow::ensure!(
            resumed.global_byte_off() == (b"first".len() + b"second".len()) as u64,
            "recovery reset the PTY byte offset to {}",
            resumed.global_byte_off()
        );
        drop(resumed);

        let data = append_after_recovery(&path)?;
        anyhow::ensure!(
            data == [
                b"first".to_vec(),
                b"second".to_vec(),
                b"after recovery".to_vec()
            ],
            "the recovered recording replayed {data:?}"
        );
        Ok(())
    }

    /// The crash can also land after a block's header reached the disk and
    /// before its payload did: the header is intact and the payload reads
    /// back as zeros to the end of the file. That block is torn too.
    #[test]
    fn append_truncates_a_final_block_whose_payload_a_crash_zero_filled() -> Result<()> {
        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();
        let (first_len, complete_len) = two_blocks_fixture(&path, b"first", b"torn block")?;
        // Keep the second block's header and zero its payload.
        let mut bytes = std::fs::read(&path)?;
        let payload_start = (first_len + BLOCK_HEADER_WIRE_SIZE) as usize;
        anyhow::ensure!(
            payload_start < complete_len as usize,
            "fixture has no payload to zero"
        );
        bytes[payload_start..].fill(0);
        std::fs::write(&path, &bytes)?;

        let data = append_after_recovery(&path)
            .map_err(|err| anyhow::anyhow!("a zero-filled final payload was refused: {err:#}"))?;
        anyhow::ensure!(
            data == [b"first".to_vec(), b"after recovery".to_vec()],
            "the recovered recording replayed {data:?}"
        );
        Ok(())
    }

    /// Recovery discards only what a crash can leave. Damage that is not a
    /// zero-filled tail — non-zero bytes where a block should start, or a
    /// zero run with data after it — is still refused, so a complete block is
    /// never silently skipped.
    #[test]
    fn append_still_refuses_non_zero_damage_after_complete_blocks() -> Result<()> {
        let cases: [(&str, Vec<u8>); 2] = [
            ("non-zero garbage", vec![0x5a; 100]),
            ("zeros followed by data", {
                let mut tail = vec![0u8; 100];
                tail.push(1);
                tail
            }),
        ];
        for (name, tail) in cases {
            let temp = NamedTempFile::new()?;
            let path = temp.path().to_path_buf();
            let complete_len = complete_blocks_fixture(&path, &[b"first"])?;
            std::fs::OpenOptions::new().append(true).open(&path)?.write_all(&tail)?;
            let damaged_len = std::fs::metadata(&path)?.len();

            let Err(err) = AhrWriter::open_append(&path, WriterConfig::default()) else {
                anyhow::bail!("{name}: open_append accepted a damaged recording");
            };
            let message = format!("{err:#}");
            anyhow::ensure!(
                message.contains(&format!("offset {complete_len}")),
                "{name}: the refusal does not name the damaged offset: {message}"
            );
            anyhow::ensure!(
                std::fs::metadata(&path)?.len() == damaged_len,
                "{name}: a refused recording was truncated"
            );
        }
        Ok(())
    }

    /// Every torn shape the hub's append path can leave in the final block
    /// recovers: the block is truncated from its start, the discard is
    /// reported, and the next append continues after the complete blocks.
    /// The zero run starts inside the block in each case — just after the
    /// magic (with the zeros running past the block's own length, as when the
    /// file system committed a longer extent), at +4, +8 and +32 of the
    /// header, and halfway through the payload.
    #[test]
    fn append_recovers_every_torn_final_block_shape() -> Result<()> {
        const TORN: &[u8] = b"torn final block payload, long enough to compress to a body";
        let header = BLOCK_HEADER_WIRE_SIZE as usize;
        for shape in ["magic only", "+4", "+8", "+32", "half payload"] {
            let temp = NamedTempFile::new()?;
            let path = temp.path().to_path_buf();
            let (first_len, full_len) = two_blocks_fixture(&path, b"first", TORN)?;
            let block = first_len as usize;
            let mut bytes = std::fs::read(&path)?;
            anyhow::ensure!(
                full_len as usize > block + header + 2,
                "{shape}: fixture's final block has no payload to tear"
            );
            match shape {
                "magic only" => {
                    bytes.truncate(block + 4);
                    bytes.resize(block + 620, 0);
                }
                "+4" => bytes[block + 4..].fill(0),
                "+8" => bytes[block + 8..].fill(0),
                "+32" => bytes[block + 32..].fill(0),
                "half payload" => {
                    let payload_len = full_len as usize - block - header;
                    bytes[block + header + payload_len / 2..].fill(0);
                }
                _ => unreachable!(),
            }
            std::fs::write(&path, &bytes)?;
            let torn_len = bytes.len() as u64;

            let report = recover_copy(&path)
                .map_err(|err| anyhow::anyhow!("{shape}: recovery refused: {err:#}"))?;
            anyhow::ensure!(
                report.recovered_len == first_len
                    && report.discarded == Some((first_len, torn_len - first_len)),
                "{shape}: recovery left {} bytes and reported {:?}, expected {first_len} \
                 bytes and Some(({first_len}, {}))",
                report.recovered_len,
                report.discarded,
                torn_len - first_len
            );
            let data = append_after_recovery(&path)
                .map_err(|err| anyhow::anyhow!("{shape}: append refused: {err:#}"))?;
            anyhow::ensure!(
                data == [b"first".to_vec(), b"after recovery".to_vec()],
                "{shape}: the recovered recording replayed {data:?}"
            );
        }
        Ok(())
    }

    /// The zero run must start *inside* the damaged block for it to count as
    /// torn. A final block that is wholly non-zero but invalid, followed by
    /// zeros that start exactly where it ends, is corruption with padding
    /// after it, not a crash's zero fill: it is refused and the file is left
    /// byte-for-byte as it was. Pins both extents `scan_block` reports — a
    /// garbage header (`BLOCK_HEADER_WIRE_SIZE`) and a valid header with a
    /// corrupt payload (`payload_end`).
    #[test]
    fn append_refuses_an_invalid_block_followed_by_zeros_at_its_end() -> Result<()> {
        const BLOCK: &[u8] = b"a block whose payload is overwritten with non-zero garbage";
        let header = BLOCK_HEADER_WIRE_SIZE as usize;
        for shape in ["corrupt payload", "garbage header"] {
            let temp = NamedTempFile::new()?;
            let path = temp.path().to_path_buf();
            let (first_len, full_len) = two_blocks_fixture(&path, b"first", BLOCK)?;
            let block = first_len as usize;
            let mut bytes = std::fs::read(&path)?;
            match shape {
                "corrupt payload" => bytes[block + header..].fill(0x5a),
                "garbage header" => {
                    bytes.truncate(block);
                    bytes.resize(block + header, 0x5a);
                }
                _ => unreachable!(),
            }
            let extent_end = bytes.len();
            anyhow::ensure!(
                shape != "corrupt payload" || extent_end == full_len as usize,
                "{shape}: fixture changed the block's extent"
            );
            bytes.resize(extent_end + 300, 0);
            std::fs::write(&path, &bytes)?;

            let Err(err) = AhrWriter::open_append(&path, WriterConfig::default()) else {
                anyhow::bail!(
                    "{shape}: open_append accepted an invalid block whose zero padding \
                     starts at its extent end ({extent_end})"
                );
            };
            let message = format!("{err:#}");
            anyhow::ensure!(
                message.contains(&format!("offset {first_len}")),
                "{shape}: the refusal does not name the damaged offset: {message}"
            );
            anyhow::ensure!(
                std::fs::read(&path)? == bytes,
                "{shape}: a refused recording was modified"
            );
        }
        Ok(())
    }

    /// Two long-lived append writers on one file (the daemon's recorder
    /// aggregator and its REST server each cache one for a session's
    /// `events.ahr`) take turns under an external lock. Each block must land
    /// after the other writer's, not at the position this writer last wrote.
    /// Observed: the later writer overwrote the earlier one's block, leaving
    /// `Invalid AHR magic` mid-file and every later event unreadable.
    #[test]
    fn interleaved_append_writers_do_not_overwrite_each_other() -> anyhow::Result<()> {
        let temp = NamedTempFile::new()?;
        let path = temp.path().to_path_buf();
        let mut first = AhrWriter::open_append(&path, WriterConfig::default())?;
        let mut second = AhrWriter::open_append(&path, WriterConfig::default())?;
        for (use_first, bytes) in [(true, "first-a"), (false, "second"), (true, "first-b")] {
            let writer = if use_first { &mut first } else { &mut second };
            writer.append_record(Record::Data(RecData::new(now_ns(), 0, bytes.into())))?;
            writer.flush_current_block()?;
        }
        let records = AhrReader::new(&path)?.read_all_records()?;
        let data: Vec<Vec<u8>> = records
            .into_iter()
            .filter_map(|record| match record {
                Record::Data(data) => Some(data.bytes),
                _ => None,
            })
            .collect();
        anyhow::ensure!(
            data == [b"first-a".to_vec(), b"second".to_vec(), b"first-b".to_vec()],
            "replayed {data:?}"
        );
        Ok(())
    }

    // ---- Tail hint (HHP-M5, audit row I6) ----------------------------------

    fn hinted_config() -> WriterConfig {
        // Quality 0 keeps a 100 MB fixture quick to compress.
        WriterConfig::default().with_brotli_quality(0).with_tail_hint(true)
    }

    /// Bytes that do not compress (xorshift64), so the fixture's blocks are
    /// as large on disk as the data they hold.
    fn noise(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// Append `blocks` blocks of `block_len` noise bytes each, one per flush.
    fn append_blocks(
        writer: &mut AhrWriter,
        seed: u64,
        blocks: usize,
        block_len: usize,
    ) -> Result<()> {
        for block in 0..blocks {
            writer.append_record(Record::Data(RecData::new(
                now_ns(),
                writer.global_byte_off(),
                noise(seed + block as u64, block_len),
            )))?;
            writer.flush_current_block()?;
        }
        Ok(())
    }

    /// What a scan of the whole file recovers (the hint ignored), on a copy.
    fn full_scan_offset(path: &Path) -> Result<u64> {
        let copy = NamedTempFile::new()?;
        std::fs::copy(path, copy.path())?;
        let mut file = OpenOptions::new().read(true).write(true).open(copy.path())?;
        Ok(recover_append_tail(&mut file, None)?.global_byte_off)
    }

    /// `reopen_recovers_only_the_tail` (HHP-M5): reopening a 100 MB
    /// recording after a clean close decodes one block, at the offset a full
    /// scan finds; and after a torn final block, it truncates only that
    /// block and still starts from the hint.
    #[test]
    fn reopen_recovers_only_the_tail() -> Result<()> {
        let (mut log, log_path) = unique_test_log("reopen_recovers_only_the_tail")?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.ahr");

        let mut writer = AhrWriter::create(&path, hinted_config())?;
        append_blocks(&mut writer, 1, 100, 1024 * 1024)?;
        let written_offset = writer.global_byte_off();
        drop(writer);
        let len = std::fs::metadata(&path)?.len();
        writeln!(log, "fixture: {len} bytes, PTY offset {written_offset}")?;
        assert!(len >= 100 * 1024 * 1024, "the fixture is 100 MB: {len}");

        let writer = AhrWriter::open_append(&path, hinted_config())?;
        let stats = writer.recovery_stats();
        writeln!(log, "clean reopen: {stats:?}")?;
        assert_eq!(
            stats,
            RecoveryStats {
                blocks_decoded: 1,
                from_hint: true
            },
            "a clean reopen decodes the last block only; log {}",
            log_path.display()
        );
        assert_eq!(writer.global_byte_off(), written_offset);
        assert_eq!(writer.global_byte_off(), full_scan_offset(&path)?);
        drop(writer);

        // A crash tears the next block: its first 30 bytes reach the file.
        let mut torn_source = Vec::new();
        {
            let scratch = dir.path().join("scratch.ahr");
            let mut scratch_writer = AhrWriter::create(&scratch, WriterConfig::default())?;
            append_blocks(&mut scratch_writer, 999, 1, 4096)?;
            drop(scratch_writer);
            torn_source.extend_from_slice(&std::fs::read(&scratch)?[..30]);
        }
        let mut file = OpenOptions::new().append(true).open(&path)?;
        file.write_all(&torn_source)?;
        drop(file);

        let writer = AhrWriter::open_append(&path, hinted_config())?;
        let stats = writer.recovery_stats();
        writeln!(log, "torn reopen: {stats:?}")?;
        assert!(
            stats.from_hint,
            "the torn tail is found from the hint: {stats:?}"
        );
        assert!(
            stats.blocks_decoded <= 2,
            "the hint's block and the torn one: {stats:?}"
        );
        assert_eq!(
            std::fs::metadata(&path)?.len(),
            len,
            "only the torn block is truncated"
        );
        assert_eq!(writer.global_byte_off(), written_offset);
        Ok(())
    }

    /// A hint that does not describe the file is ignored and the file scanned
    /// whole: one copied with its recording (another inode), one left from
    /// before the file was recreated, one torn.
    #[test]
    fn a_hint_that_does_not_match_the_file_is_ignored() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.ahr");
        let mut writer = AhrWriter::create(&path, hinted_config())?;
        append_blocks(&mut writer, 3, 5, 512)?;
        drop(writer);
        let hint_path = tail_hint_path(&path);
        assert!(hint_path.exists(), "closing writes the hint");

        // Copied next to its hint: the identity differs.
        #[cfg(unix)]
        {
            let copy = dir.path().join("copy.ahr");
            std::fs::copy(&path, &copy)?;
            std::fs::copy(&hint_path, tail_hint_path(&copy))?;
            let writer = AhrWriter::open_append(&copy, hinted_config())?;
            assert_eq!(
                writer.recovery_stats(),
                RecoveryStats {
                    blocks_decoded: 5,
                    from_hint: false
                }
            );
        }

        // Torn: scanned whole, and the open leaves a good hint again.
        std::fs::write(&hint_path, b"AHRTAIL1 torn")?;
        let writer = AhrWriter::open_append(&path, hinted_config())?;
        assert_eq!(
            writer.recovery_stats(),
            RecoveryStats {
                blocks_decoded: 5,
                from_hint: false
            }
        );
        drop(writer);
        let writer = AhrWriter::open_append(&path, hinted_config())?;
        assert!(
            writer.recovery_stats().from_hint,
            "{:?}",
            writer.recovery_stats()
        );
        drop(writer);

        // Recreated: `create` removes the old hint, so nothing stale remains.
        let stale = std::fs::read(&hint_path)?;
        let mut writer = AhrWriter::create(&path, WriterConfig::default())?;
        assert!(!hint_path.exists(), "create removes the old hint");
        append_blocks(&mut writer, 4, 2, 512)?;
        drop(writer);
        std::fs::write(&hint_path, stale)?;
        let writer = AhrWriter::open_append(&path, hinted_config())?;
        assert!(
            !writer.recovery_stats().from_hint,
            "a hint past the new file is not used"
        );
        assert_eq!(writer.global_byte_off(), 1024);
        Ok(())
    }

    /// Two writers appending to one file (under the caller's lock, as the
    /// daemon's aggregator and the hub do): the one whose end moved stops
    /// writing hints, and every reopen still finds the offset a full scan
    /// finds.
    #[test]
    fn a_writer_another_appended_behind_keeps_the_hint_valid() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.ahr");
        let mut first = AhrWriter::create(&path, hinted_config())?;
        append_blocks(&mut first, 5, 2, 700)?;
        let mut second = AhrWriter::open_append(&path, hinted_config())?;
        append_blocks(&mut second, 6, 3, 300)?;
        drop(second);
        // The first writer's end moved: it appends, but writes no hint.
        append_blocks(&mut first, 7, 1, 100)?;
        drop(first);

        let expected = full_scan_offset(&path)?;
        assert_eq!(expected, 2 * 700 + 3 * 300 + 100);
        let writer = AhrWriter::open_append(&path, hinted_config())?;
        assert_eq!(writer.global_byte_off(), expected);
        assert!(
            writer.recovery_stats().from_hint,
            "the second writer's hint is a valid prefix"
        );
        Ok(())
    }

    /// With the hint off (the default), nothing is read or written beside the
    /// recording.
    #[test]
    fn no_hint_without_the_option() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("events.ahr");
        let mut writer = AhrWriter::create(&path, WriterConfig::default())?;
        append_blocks(&mut writer, 8, 2, 100)?;
        drop(writer);
        assert!(!tail_hint_path(&path).exists());
        let writer = AhrWriter::open_append(&path, WriterConfig::default())?;
        assert_eq!(
            writer.recovery_stats(),
            RecoveryStats {
                blocks_decoded: 2,
                from_hint: false
            }
        );
        Ok(())
    }

    /// A recording holds a plaintext transcript (nothing seals it at rest yet:
    /// `specs/Encrypted-Chat-History-Database.md` § "Known Defects", item 6),
    /// so the writer makes it owner-only whatever the umask. Under the most
    /// permissive umask (`0o000`), a new recording and its tail hint are
    /// `0600` and the directories created for them `0700`, through both
    /// `create` and `open_append`; an existing file is narrowed before it is
    /// written, and never widened; an existing directory keeps its mode.
    #[cfg(unix)]
    #[test]
    fn recordings_are_owner_only_even_with_permissive_umask() {
        crate::permissive_umask_test::run_under_permissive_umask(
            "writer::tests::recordings_are_owner_only_even_with_permissive_umask",
            recordings_are_owner_only_under_the_current_umask,
        );
    }

    #[cfg(unix)]
    fn recordings_are_owner_only_under_the_current_umask() {
        use std::os::unix::fs::PermissionsExt as _;

        fn mode(path: &Path) -> u32 {
            std::fs::symlink_metadata(path)
                .unwrap_or_else(|error| panic!("metadata of {}: {error}", path.display()))
                .permissions()
                .mode()
                & 0o7777
        }
        fn set_mode(path: &Path, mode: u32) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .unwrap_or_else(|error| panic!("chmod {}: {error}", path.display()));
        }
        /// One block, then a clean close, which also writes the tail hint.
        fn record_one_block(mut writer: AhrWriter) {
            writer
                .append_record(Record::Data(RecData::new(1, 0, b"owner-only".to_vec())))
                .expect("append a record");
            writer.finalize().expect("finalize the recording");
        }
        let config = || WriterConfig::default().with_tail_hint(true);

        let dir = tempfile::tempdir().expect("temp dir");
        // Every mode that is not what it must be, so a failure names them all.
        let mut wrong = Vec::new();
        let mut check_mode = |what: &str, path: &Path, want: u32| {
            let got = mode(path);
            if got != want {
                wrong.push(format!("{what} {}: {got:o}, want {want:o}", path.display()));
            }
        };

        // New recordings, in directories that do not exist yet: `create`
        // (`ah agent record`) and `open_append` (the daemon's `events.ahr`).
        let created = dir.path().join("created/session/recording.ahr");
        record_one_block(AhrWriter::create(&created, config()).expect("create"));
        let appended = dir.path().join("appended/session/events.ahr");
        record_one_block(AhrWriter::open_append(&appended, config()).expect("open_append"));
        for (how, file) in [("create", &created), ("open_append", &appended)] {
            check_mode(&format!("new recording ({how})"), file, 0o600);
            check_mode(
                &format!("new tail hint ({how})"),
                &tail_hint_path(file),
                0o600,
            );
            let session_dir = file.parent().expect("session dir");
            check_mode(&format!("new directory ({how})"), session_dir, 0o700);
            let top_dir = session_dir.parent().expect("top dir");
            check_mode(&format!("new parent directory ({how})"), top_dir, 0o700);
        }

        // An existing recording that was readable by others is narrowed when
        // it is reopened, and so is a file `create` truncates.
        set_mode(&appended, 0o644);
        record_one_block(AhrWriter::open_append(&appended, config()).expect("reopen"));
        check_mode("reopened recording", &appended, 0o600);
        let existing = dir.path().join("existing.ahr");
        std::fs::write(&existing, b"old contents").expect("write an existing file");
        set_mode(&existing, 0o666);
        record_one_block(AhrWriter::create(&existing, config()).expect("create over it"));
        check_mode("file truncated by create", &existing, 0o600);

        // Narrowing only clears bits: an owner-only file keeps a narrower mode.
        let narrower = dir.path().join("narrower.ahr");
        std::fs::write(&narrower, b"").expect("write a narrower file");
        set_mode(&narrower, 0o200);
        record_one_block(AhrWriter::create(&narrower, config()).expect("create over 0200"));
        check_mode("owner-only existing file", &narrower, 0o200);

        // A directory that already exists is not the writer's to change.
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).expect("create a shared dir");
        set_mode(&shared, 0o755);
        record_one_block(AhrWriter::create(shared.join("r.ahr"), config()).expect("create"));
        check_mode("existing directory", &shared, 0o755);

        assert!(
            wrong.is_empty(),
            "recordings are not owner-only under umask 000:\n{}",
            wrong.join("\n")
        );
    }
}

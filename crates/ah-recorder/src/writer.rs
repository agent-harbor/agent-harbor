// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Block writer for .ahr files with Brotli compression
//
// Accumulates records in memory and flushes them as compressed blocks
// when size or time thresholds are exceeded.

use crate::format::{AhrBlockHeader, Record};
use anyhow::{Context, Result};
use brotli::enc::BrotliEncoderParams;
use std::fs::File;
use std::io::{Seek, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, trace};

/// Default Brotli quality level (q=4 for fast/compact balance)
const DEFAULT_BROTLI_QUALITY: u32 = 4;

/// Default maximum uncompressed block size (256 KiB)
const DEFAULT_MAX_BLOCK_SIZE: usize = 256 * 1024;

/// Default maximum time before flushing a block (250ms)
const DEFAULT_MAX_BLOCK_TIME: Duration = Duration::from_millis(250);

/// Configuration for the block writer
#[derive(Debug, Clone)]
pub struct WriterConfig {
    /// Brotli compression quality (0-11)
    pub brotli_quality: u32,
    /// Maximum uncompressed block size in bytes before flushing
    pub max_block_size: usize,
    /// Maximum time before flushing a block
    pub max_block_time: Duration,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self {
            brotli_quality: DEFAULT_BROTLI_QUALITY,
            max_block_size: DEFAULT_MAX_BLOCK_SIZE,
            max_block_time: DEFAULT_MAX_BLOCK_TIME,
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
}

impl AhrWriter {
    /// Open an existing AHR file in append mode, or create a new one if
    /// it doesn't exist. New blocks are written after the existing
    /// content; the AHR format treats each block as independent so this
    /// preserves all prior records.
    ///
    /// Used by the M9 daemon-side aggregator to resume aggregation
    /// across daemon restarts without truncating the partial
    /// `events.ahr` left by the previous daemon process.
    pub fn open_append<P: AsRef<Path>>(path: P, config: WriterConfig) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create parent directory: {}", parent.display())
                })?;
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_ref())
            .context("Failed to open .ahr file for append")?;
        debug!(
            path = ?path.as_ref(),
            brotli_quality = config.brotli_quality,
            max_block_size = config.max_block_size,
            "Opened AHR writer in append mode"
        );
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
        })
    }

    /// Create a new writer with the given file path and config.
    ///
    /// Creates parent directories if they don't exist.
    pub fn create<P: AsRef<Path>>(path: P, config: WriterConfig) -> Result<Self> {
        // Create parent directories if they don't exist.
        // This is necessary for recording to work in clean environments (e.g., tests)
        // where the recordings directory structure hasn't been created yet.
        if let Some(parent) = path.as_ref().parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create parent directory: {}", parent.display())
                })?;
            }
        }

        let file = File::create(path.as_ref()).context("Failed to create .ahr file")?;

        debug!(
            path = ?path.as_ref(),
            brotli_quality = config.brotli_quality,
            max_block_size = config.max_block_size,
            "Created AHR writer"
        );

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
        })
    }

    /// Append a record to the current block
    ///
    /// May trigger a block flush if size or time thresholds are exceeded.
    pub fn append_record(&mut self, record: Record) -> Result<()> {
        if self.finalized {
            anyhow::bail!("Cannot append to finalized writer");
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
        let offset = self.file.stream_position().context("Failed to query AHR file offset")?;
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

        header.write_to(&mut self.file).context("Failed to write block header")?;

        // Write compressed payload
        self.file.write_all(&compressed).context("Failed to write compressed block")?;

        debug!(
            record_count = header.record_count,
            uncompressed_len = uncompressed_len,
            compressed_len = compressed_len,
            ratio = (compressed_len as f64 / uncompressed_len as f64),
            is_final = is_final,
            "Flushed block"
        );

        // Reset state for next block
        self.current_start_byte_off = self.global_byte_off;
        self.current_records.clear();
        self.current_size = 0;
        self.current_start_ts = None;
        self.block_start_time = Instant::now();

        Ok(())
    }

    /// Finalize the writer, flushing any remaining data and marking the last block
    pub fn finalize(mut self) -> Result<()> {
        if self.finalized {
            return Ok(());
        }

        self.flush_block(true)?;
        self.file.sync_all().context("Failed to sync file")?;
        self.finalized = true;

        debug!("Finalized AHR writer");
        Ok(())
    }

    /// Get the current global byte offset
    pub fn global_byte_off(&self) -> u64 {
        self.global_byte_off
    }

    /// Get the current uncompressed bytes buffered in the pending AHR block.
    pub fn pending_uncompressed_size(&self) -> usize {
        self.current_size
    }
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
    use tempfile::NamedTempFile;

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
}

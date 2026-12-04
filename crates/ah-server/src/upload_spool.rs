// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable upload spool of the `--remote-server` uploader
//! ([`crate::uploader::AhrUploader`]; FHA-M5, plan
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`; issue
//! `2026-12-02-the-recording-uploader-holds-a-hub-outage-in-memory-and-a-daemon-restart-drops-the-unacked-tail`).
//!
//! The uploader numbers what it sends by the producer's sequence number and
//! sends records `events.ahr` does not hold in that form (a repeated
//! checkpoint report is uploaded but not written; a session under a
//! third-party grant keeps only a digest of each event), so it cannot resume
//! from `events.ahr`. It keeps its own spool beside the recording instead: the
//! exact frames it uploads, in order, in append-only segments
//! `<recordings>/<session>/events.ahr.upload.<n>`. The acknowledged boundary
//! stays the `<events.ahr>.uploaded` marker; a segment whose records are all
//! acknowledged is deleted.
//!
//! Each entry is `seq` (u64, little-endian), `len` (u32, little-endian), a
//! checksum (u32: the first four bytes of the SHA-256 of `seq`, `len` and the
//! record) and the record's bytes. An entry cut short by a crash during its
//! write fails its length or checksum when the spool is opened: it and
//! anything after it in that segment are dropped (the segment is truncated
//! there), since the producer had not seen it written and it was never
//! acknowledged.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tracing::warn;

use crate::uploader::EncodedFrame;

/// The file name prefix of a spool segment, beside `events.ahr`.
const SEGMENT_PREFIX: &str = "events.ahr.upload.";
/// `seq` + `len` + checksum.
const HEADER_LEN: usize = 8 + 4 + 4;

/// How the uploader spools and bounds a session's unacknowledged frames.
#[derive(Debug, Clone)]
pub struct SpoolConfig {
    /// A segment is closed, and a new one started, once it holds this many
    /// bytes.
    pub segment_bytes: u64,
    /// The most frames of a session held in memory; the rest wait in the
    /// spool and are read back as the queue drains.
    pub max_pending_frames: usize,
    /// The most bytes of a session's frames held in memory.
    pub max_pending_bytes: usize,
    /// A spool is logged at `warn` when it passes this size, and again at
    /// each further multiple of it.
    pub warn_every_bytes: u64,
    /// The most bytes a session's spool may hold. An append past it fails
    /// like a full disk would: the session's upload goes on from memory
    /// (see [`crate::uploader`]). No limit by default.
    pub max_spool_bytes: u64,
}

impl Default for SpoolConfig {
    fn default() -> Self {
        Self {
            segment_bytes: 8 * 1024 * 1024,
            max_pending_frames: 4096,
            max_pending_bytes: 16 * 1024 * 1024,
            warn_every_bytes: 256 * 1024 * 1024,
            max_spool_bytes: u64::MAX,
        }
    }
}

/// One segment's span of the spool.
#[derive(Debug, Clone, Copy)]
struct Segment {
    first_seq: u64,
    last_seq: u64,
    bytes: u64,
}

/// A session's upload spool (see the module documentation).
#[derive(Debug)]
pub(crate) struct UploadSpool {
    dir: PathBuf,
    segments: BTreeMap<u64, Segment>,
    /// The segment being appended to, open for appending.
    writer: Option<(u64, File)>,
    total_bytes: u64,
    /// The size at which the spool is next logged at `warn`.
    next_warn: u64,
    /// The last sequence number the spool held when this process opened it:
    /// what an earlier daemon left, as opposed to what this one appended.
    last_seq_at_open: Option<u64>,
}

fn segment_path(dir: &Path, index: u64) -> PathBuf {
    dir.join(format!("{SEGMENT_PREFIX}{index}"))
}

fn checksum(seq: u64, record: &[u8]) -> u32 {
    let mut hasher = Sha256::new();
    hasher.update(seq.to_le_bytes());
    hasher.update((record.len() as u32).to_le_bytes());
    hasher.update(record);
    let digest = hasher.finalize();
    u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
}

/// One entry's bytes.
fn encode_entry(frame: &EncodedFrame) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + frame.record_bytes.len());
    out.extend_from_slice(&frame.seq.to_le_bytes());
    out.extend_from_slice(&(frame.record_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(frame.seq, &frame.record_bytes).to_le_bytes());
    out.extend_from_slice(&frame.record_bytes);
    out
}

/// The whole entries at the front of `buf`, and how many bytes they take; a
/// short or corrupt entry ends the scan.
fn decode_entries(buf: &[u8]) -> (Vec<EncodedFrame>, usize) {
    let mut frames = Vec::new();
    let mut at = 0;
    while buf.len() - at >= HEADER_LEN {
        let header = &buf[at..at + HEADER_LEN];
        let seq = u64::from_le_bytes(header[0..8].try_into().expect("8 bytes"));
        let len = u32::from_le_bytes(header[8..12].try_into().expect("4 bytes")) as usize;
        let sum = u32::from_le_bytes(header[12..16].try_into().expect("4 bytes"));
        let start = at + HEADER_LEN;
        let Some(end) = start.checked_add(len).filter(|end| *end <= buf.len()) else {
            break;
        };
        let record = &buf[start..end];
        if checksum(seq, record) != sum {
            break;
        }
        frames.push(EncodedFrame {
            seq,
            record_bytes: record.to_vec(),
        });
        at = end;
    }
    (frames, at)
}

fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    File::open(path)?.read_to_end(&mut buf)?;
    Ok(buf)
}

impl UploadSpool {
    /// Open the spool in the session's recording directory `dir`, reading
    /// what an earlier daemon left. A torn entry is dropped with what follows
    /// it in its segment, and the segment truncated there; an empty segment
    /// is deleted.
    pub(crate) fn open(dir: &Path, config: &SpoolConfig) -> std::io::Result<Self> {
        let mut indexes: Vec<u64> = match std::fs::read_dir(dir) {
            Ok(entries) => entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .and_then(|name| name.strip_prefix(SEGMENT_PREFIX))
                        .and_then(|index| index.parse::<u64>().ok())
                })
                .collect(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err),
        };
        indexes.sort_unstable();
        let mut segments = BTreeMap::new();
        let mut total_bytes = 0;
        for index in indexes {
            let path = segment_path(dir, index);
            let buf = read_file(&path)?;
            let (frames, good) = decode_entries(&buf);
            if good < buf.len() {
                warn!(
                    segment = %path.display(),
                    kept_bytes = good,
                    dropped_bytes = buf.len() - good,
                    "uploader: a torn entry ends this upload spool segment (a write cut short); it and what follows are dropped"
                );
                OpenOptions::new().write(true).open(&path)?.set_len(good as u64)?;
            }
            let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
                std::fs::remove_file(&path)?;
                continue;
            };
            segments.insert(
                index,
                Segment {
                    first_seq: first.seq,
                    last_seq: last.seq,
                    bytes: good as u64,
                },
            );
            total_bytes += good as u64;
        }
        let last_seq_at_open = segments.values().map(|segment| segment.last_seq).max();
        let mut spool = Self {
            dir: dir.to_path_buf(),
            segments,
            writer: None,
            total_bytes,
            next_warn: config.warn_every_bytes,
            last_seq_at_open,
        };
        spool.advance_warn(config);
        Ok(spool)
    }

    /// Move the next warning past the current size without logging (a size
    /// an earlier daemon already reported).
    fn advance_warn(&mut self, config: &SpoolConfig) {
        while self.total_bytes >= self.next_warn {
            self.next_warn = self.next_warn.saturating_add(config.warn_every_bytes.max(1));
        }
    }

    /// The last sequence number the spool holds.
    #[cfg(test)]
    pub(crate) fn last_seq(&self) -> Option<u64> {
        self.segments.values().map(|segment| segment.last_seq).max()
    }

    /// The last sequence number an earlier daemon left in the spool (what it
    /// held when this process opened it).
    pub(crate) fn last_seq_at_open(&self) -> Option<u64> {
        self.last_seq_at_open
    }

    /// The bytes the spool holds.
    pub(crate) fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Append `frame`, written through to the file before this returns. Fails
    /// when the write fails (a full disk) or the spool would pass
    /// [`SpoolConfig::max_spool_bytes`]. Returns the size the spool passed for
    /// a warning, when it passed one.
    pub(crate) fn append(
        &mut self,
        frame: &EncodedFrame,
        config: &SpoolConfig,
    ) -> std::io::Result<Option<u64>> {
        let entry = encode_entry(frame);
        if self.total_bytes.saturating_add(entry.len() as u64) > config.max_spool_bytes {
            return Err(std::io::Error::other(format!(
                "the upload spool is full ({} bytes, at most {})",
                self.total_bytes, config.max_spool_bytes
            )));
        }
        let rolls = match &self.writer {
            None => true,
            Some((index, _)) => self
                .segments
                .get(index)
                .is_none_or(|segment| segment.bytes >= config.segment_bytes),
        };
        if rolls {
            std::fs::create_dir_all(&self.dir)?;
            let index = self.segments.keys().next_back().map_or(0, |last| last + 1);
            let file = OpenOptions::new()
                .create_new(true)
                .append(true)
                .open(segment_path(&self.dir, index))?;
            self.writer = Some((index, file));
        }
        let (index, file) = self.writer.as_mut().expect("a segment is open");
        if let Err(err) = file.write_all(&entry) {
            // What was written of the entry is torn; the next open drops it.
            // Appending after it would hide later entries behind it.
            self.writer = None;
            return Err(err);
        }
        let segment = self.segments.entry(*index).or_insert(Segment {
            first_seq: frame.seq,
            last_seq: frame.seq,
            bytes: 0,
        });
        segment.first_seq = segment.first_seq.min(frame.seq);
        segment.last_seq = segment.last_seq.max(frame.seq);
        segment.bytes += entry.len() as u64;
        self.total_bytes += entry.len() as u64;
        if self.total_bytes >= self.next_warn {
            let passed = self.next_warn;
            self.advance_warn(config);
            return Ok(Some(passed));
        }
        Ok(None)
    }

    /// The spooled frames from `from_seq` on, in order: at most `max_frames`
    /// of them and about `max_bytes` (at least one frame). The flag says
    /// whether they reach the end of the spool.
    pub(crate) fn read_from(
        &self,
        from_seq: u64,
        max_frames: usize,
        max_bytes: usize,
    ) -> std::io::Result<(Vec<EncodedFrame>, bool)> {
        let mut out = Vec::new();
        let mut bytes = 0usize;
        for (index, segment) in &self.segments {
            if segment.last_seq < from_seq {
                continue;
            }
            let buf = match read_file(&segment_path(&self.dir, *index)) {
                Ok(buf) => buf,
                // Deleted by another uploader of the same recordings (the
                // switch-os flush) once the hub acknowledged it.
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let (frames, _) = decode_entries(&buf);
            for frame in frames.into_iter().filter(|frame| frame.seq >= from_seq) {
                if out.len() >= max_frames
                    || (!out.is_empty() && bytes + frame.record_bytes.len() > max_bytes)
                {
                    return Ok((out, false));
                }
                bytes += frame.record_bytes.len();
                out.push(frame);
            }
        }
        Ok((out, true))
    }

    /// The hub acknowledged every record up to `acked`: delete the segments
    /// that hold nothing past it.
    pub(crate) fn acknowledge(&mut self, acked: u64) -> std::io::Result<()> {
        let done: Vec<u64> = self
            .segments
            .iter()
            .filter(|(_, segment)| segment.last_seq <= acked)
            .map(|(index, _)| *index)
            .collect();
        for index in done {
            if self.writer.as_ref().is_some_and(|(open, _)| *open == index) {
                self.writer = None;
            }
            match std::fs::remove_file(segment_path(&self.dir, index)) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
            if let Some(segment) = self.segments.remove(&index) {
                self.total_bytes -= segment.bytes;
            }
        }
        Ok(())
    }

    /// Where the spool's segments are, for whatever reports a stopped upload.
    pub(crate) fn location(dir: &Path) -> String {
        format!("{}/{SEGMENT_PREFIX}*", dir.display())
    }

    /// Whether `dir` holds any spool segment.
    pub(crate) fn exists_in(dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                entry.file_name().to_str().is_some_and(|name| name.starts_with(SEGMENT_PREFIX))
            })
        })
    }

    #[cfg(test)]
    fn segment_count(&self) -> usize {
        self.segments.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(seq: u64, size: usize) -> EncodedFrame {
        EncodedFrame {
            seq,
            record_bytes: vec![(seq % 251) as u8; size],
        }
    }

    fn small(segment_bytes: u64) -> SpoolConfig {
        SpoolConfig {
            segment_bytes,
            ..SpoolConfig::default()
        }
    }

    fn seqs(frames: &[EncodedFrame]) -> Vec<u64> {
        frames.iter().map(|frame| frame.seq).collect()
    }

    #[test]
    fn segments_roll_at_their_size_and_go_once_acknowledged() {
        let tmp = tempfile::tempdir().unwrap();
        let config = small(250);
        let mut spool = UploadSpool::open(tmp.path(), &config).unwrap();
        for seq in 1..=10 {
            spool.append(&frame(seq, 100), &config).unwrap();
        }
        // 116 bytes an entry: three to a 250-byte segment.
        assert_eq!(spool.segment_count(), 4);
        assert_eq!(spool.last_seq(), Some(10));
        spool.acknowledge(6).unwrap();
        assert_eq!(spool.segment_count(), 2, "segments 1-3 and 4-6 are deleted");
        assert!(!segment_path(tmp.path(), 0).exists());
        let (rest, end) = spool.read_from(7, usize::MAX, usize::MAX).unwrap();
        assert_eq!(seqs(&rest), vec![7, 8, 9, 10]);
        assert!(end);
        spool.acknowledge(10).unwrap();
        assert_eq!(spool.segment_count(), 0);
        assert_eq!(spool.total_bytes(), 0);
        // Appending after everything was acknowledged starts a new segment.
        spool.append(&frame(11, 10), &config).unwrap();
        assert_eq!(
            seqs(&spool.read_from(0, 10, usize::MAX).unwrap().0),
            vec![11]
        );
    }

    #[test]
    fn a_torn_last_entry_is_dropped_and_the_entries_before_it_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let config = small(u64::MAX);
        let mut spool = UploadSpool::open(tmp.path(), &config).unwrap();
        for seq in 1..=5 {
            spool.append(&frame(seq, 40), &config).unwrap();
        }
        drop(spool);
        // A crash in the middle of the last entry's write.
        let path = segment_path(tmp.path(), 0);
        let len = std::fs::metadata(&path).unwrap().len();
        OpenOptions::new().write(true).open(&path).unwrap().set_len(len - 7).unwrap();

        let mut reopened = UploadSpool::open(tmp.path(), &config).unwrap();
        assert_eq!(reopened.last_seq(), Some(4));
        let (frames, _) = reopened.read_from(1, usize::MAX, usize::MAX).unwrap();
        assert_eq!(seqs(&frames), vec![1, 2, 3, 4]);
        assert_eq!(frames[3].record_bytes, frame(4, 40).record_bytes);
        // The segment was truncated at the last whole entry, so appending
        // after it reads back.
        reopened.append(&frame(5, 40), &config).unwrap();
        let (frames, _) = reopened.read_from(1, usize::MAX, usize::MAX).unwrap();
        assert_eq!(seqs(&frames), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn a_corrupted_entry_fails_its_checksum() {
        let tmp = tempfile::tempdir().unwrap();
        let config = small(u64::MAX);
        let mut spool = UploadSpool::open(tmp.path(), &config).unwrap();
        for seq in 1..=3 {
            spool.append(&frame(seq, 40), &config).unwrap();
        }
        drop(spool);
        let path = segment_path(tmp.path(), 0);
        let mut bytes = std::fs::read(&path).unwrap();
        // Flip a byte of the third entry's record.
        let at = 2 * (HEADER_LEN + 40) + HEADER_LEN + 5;
        bytes[at] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();
        let reopened = UploadSpool::open(tmp.path(), &config).unwrap();
        assert_eq!(reopened.last_seq(), Some(2));
    }

    #[test]
    fn a_read_crosses_segment_boundaries_and_stops_at_its_bound() {
        let tmp = tempfile::tempdir().unwrap();
        let config = small(250);
        let mut spool = UploadSpool::open(tmp.path(), &config).unwrap();
        for seq in 1..=10 {
            spool.append(&frame(seq, 100), &config).unwrap();
        }
        let (frames, end) = spool.read_from(2, 4, usize::MAX).unwrap();
        assert_eq!(
            seqs(&frames),
            vec![2, 3, 4, 5],
            "from the first segment into the second"
        );
        assert!(!end);
        let (frames, end) = spool.read_from(6, usize::MAX, 250).unwrap();
        assert_eq!(seqs(&frames), vec![6, 7], "the byte bound");
        assert!(!end);
        let (frames, end) = spool.read_from(9, usize::MAX, usize::MAX).unwrap();
        assert_eq!(seqs(&frames), vec![9, 10]);
        assert!(end);
        // A reopened spool reads the same.
        let reopened = UploadSpool::open(tmp.path(), &config).unwrap();
        assert_eq!(
            seqs(&reopened.read_from(1, usize::MAX, usize::MAX).unwrap().0).len(),
            10
        );
    }

    #[test]
    fn a_full_spool_refuses_the_append_and_keeps_what_it_holds() {
        let tmp = tempfile::tempdir().unwrap();
        let config = SpoolConfig {
            max_spool_bytes: 300,
            ..small(u64::MAX)
        };
        let mut spool = UploadSpool::open(tmp.path(), &config).unwrap();
        spool.append(&frame(1, 100), &config).unwrap();
        spool.append(&frame(2, 100), &config).unwrap();
        let err = spool.append(&frame(3, 100), &config).unwrap_err();
        assert!(err.to_string().contains("full"), "{err}");
        assert_eq!(
            seqs(&spool.read_from(1, 10, usize::MAX).unwrap().0),
            vec![1, 2]
        );
    }

    #[test]
    fn the_spool_warns_at_each_multiple_of_its_warning_size() {
        let tmp = tempfile::tempdir().unwrap();
        let config = SpoolConfig {
            warn_every_bytes: 300,
            ..small(u64::MAX)
        };
        let mut spool = UploadSpool::open(tmp.path(), &config).unwrap();
        let passed: Vec<u64> = (1..=6)
            .filter_map(|seq| spool.append(&frame(seq, 100), &config).unwrap())
            .collect();
        // 116 bytes an entry: past 300 at the 3rd, past 600 at the 6th.
        assert_eq!(passed, vec![300, 600]);
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Following a session's growing `events.ahr` without reading it whole.
//!
//! The daemon's upstream (`crate::direct_upstream`) uploads each session's
//! recording to a server batch by batch, and once caught up sends what the
//! session appends. It used to read and decode the whole recording on every
//! pass to do so: for a live session that had recorded 435 MB that was half a
//! gigabyte decoded about every half second, and the daemon grew to 7.4 GB
//! (AH-MEM-CAP, `specs/Process-Memory-Bounds.md` PMB-AREQ1).
//!
//! [`RecordingTail`] keeps, instead, how far it has read: the offset of the
//! first block not read yet, how many records come before it, and what the
//! records read so far said of the session's lifecycle. Each pass decodes only
//! the blocks appended since, one at a time, and a batch to upload is read
//! from the block that holds its first record. What a pass holds is one block
//! of the recording (at most 256 KiB as `ah_recorder::writer` cuts them) and
//! one batch of records, however long the recording is.
//!
//! The AHR block layout is in `specs/ah-agent-record.md` § "AHR File Format";
//! every block is compressed on its own, which is what lets a reader start at
//! any block boundary.

use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

use ah_recorder::AhrReader;
use ah_recorder::format::Record;
use ah_recorder::reader::AhrBlockSpan;

use crate::session_adoption::RecordedLifecycle;

/// A block boundary of the recording: the byte offset of a block's header and
/// the ordinal (0-based) of the block's first record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct BlockStart {
    offset: u64,
    first_record: u64,
}

/// How far a session's recording has been read, and what it said.
#[derive(Debug, Default)]
pub(crate) struct RecordingTail {
    /// The first block not read yet. Every record before it was folded into
    /// [`Self::lifecycle`].
    scanned: BlockStart,
    lifecycle: RecordedLifecycle,
    /// A startup-reconciliation mark read, awaiting the status it explains
    /// ([`RecordedLifecycle::observe`]).
    pending_mark: Option<u64>,
    /// The block the last [`Self::read`] started in: the next batch, which
    /// starts at or after it, is read from there.
    resume: BlockStart,
}

impl RecordingTail {
    /// Read the complete blocks `path` gained since the last call, given that
    /// the file is `len` bytes long now. A block its writer is still appending
    /// is read by a later call. A file shorter than what was read was
    /// replaced: it is read again from its start.
    pub(crate) fn catch_up(&mut self, path: &Path, len: u64) -> io::Result<()> {
        if len < self.scanned.offset {
            *self = Self::default();
        }
        if len == self.scanned.offset {
            return Ok(());
        }
        let mut reader = open(path)?;
        while let Some(block) = reader.block_at(self.scanned.offset, len)? {
            for record in reader.read_block_records(&block)? {
                if let Record::AgentEvent(event) = &record {
                    self.lifecycle.observe_record(
                        event.event_kind_tag,
                        &event.payload,
                        &mut self.pending_mark,
                    );
                }
            }
            self.scanned = BlockStart {
                offset: block.end,
                first_record: self.scanned.first_record + u64::from(block.record_count),
            };
        }
        Ok(())
    }

    /// The records in the blocks read so far.
    pub(crate) fn records(&self) -> u64 {
        self.scanned.first_record
    }

    /// What the records read so far say of the session's lifecycle.
    pub(crate) fn lifecycle(&self) -> &RecordedLifecycle {
        &self.lifecycle
    }

    /// Records `start..end` of the recording, by ordinal (0-based); `end` is
    /// at most [`Self::records`]. Only the blocks holding them are decoded,
    /// found from the block the previous read started in, or from the start
    /// of the file when `start` lies before that one (the server lost the
    /// session and it is sent again from its first record).
    pub(crate) fn read(&mut self, path: &Path, start: u64, end: u64) -> io::Result<Vec<Record>> {
        let end = end.min(self.records());
        if start >= end {
            return Ok(Vec::new());
        }
        if self.resume.first_record > start {
            self.resume = BlockStart::default();
        }
        let mut reader = open(path)?;
        let mut records = Vec::with_capacity((end - start) as usize);
        let mut at = self.resume;
        while at.first_record < end {
            let block = next_block(&mut reader, at, self.scanned.offset)?;
            let next = BlockStart {
                offset: block.end,
                first_record: at.first_record + u64::from(block.record_count),
            };
            if next.first_record <= start {
                // Wholly before the batch: skipped on its header alone.
                self.resume = next;
            } else {
                let skip = start.saturating_sub(at.first_record) as usize;
                let take = (end - at.first_record.max(start)) as usize;
                records
                    .extend(reader.read_block_records(&block)?.into_iter().skip(skip).take(take));
            }
            at = next;
        }
        Ok(records)
    }
}

fn open(path: &Path) -> io::Result<AhrReader<BufReader<File>>> {
    AhrReader::new(path)
}

/// The complete block at `at`, which [`RecordingTail::catch_up`] already read
/// up to `scanned_end`: one missing there means the file changed under it.
fn next_block(
    reader: &mut AhrReader<BufReader<File>>,
    at: BlockStart,
    scanned_end: u64,
) -> io::Result<AhrBlockSpan> {
    reader.block_at(at.offset, scanned_end)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "no complete block at offset {} of a recording read before",
                at.offset
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus};
    use ah_rest_server::ahr_events::{AhrEventWriterRegistry, events_ahr_path};

    fn log(i: u32) -> SessionEvent {
        SessionEvent::log(
            SessionLogLevel::Info,
            format!("line {i}"),
            None,
            1_700_000_000_000 + u64::from(i),
        )
    }

    /// Writes `from..to` as log events, flushing a block every `per_block`.
    fn write(registry: &AhrEventWriterRegistry, session: &str, from: u32, to: u32, per_block: u32) {
        for i in from..to {
            registry.write_event(session, &log(i), i).unwrap();
            if (i + 1) % per_block == 0 {
                registry.flush_session(session);
            }
        }
        registry.flush_session(session);
    }

    fn message_of(record: &Record) -> String {
        let Record::AgentEvent(event) = record else {
            panic!("not an agent event: {record:?}");
        };
        let event: SessionEvent = serde_json::from_slice(&event.payload).unwrap();
        let SessionEvent::Log(log) = event else {
            panic!("not a log event");
        };
        String::from_utf8(log.message.to_vec()).unwrap()
    }

    fn len(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().len()
    }

    /// Every range reads exactly the records `read_all_records` holds there,
    /// in order, across block boundaries, forward and back.
    #[test]
    fn a_range_reads_what_the_whole_file_holds_there() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        write(&registry, "s", 0, 50, 7);
        let path = events_ahr_path(tmp.path(), "s");
        let all = AhrReader::new(&path).unwrap().read_all_records().unwrap();
        let mut tail = RecordingTail::default();
        tail.catch_up(&path, len(&path)).unwrap();
        assert_eq!(tail.records(), all.len() as u64);
        let total = all.len() as u64;
        for (start, end) in [
            (0, 3),
            (3, 20),
            (20, 21),
            (21, total),
            (5, 9),
            (0, total),
            (total, total),
        ] {
            let got = tail.read(&path, start, end).unwrap();
            assert_eq!(
                got,
                all[start as usize..end as usize],
                "records {start}..{end}"
            );
        }
        assert!(all.iter().filter(|r| matches!(r, Record::AgentEvent(_))).count() >= 50);
        let first = all.iter().position(|r| matches!(r, Record::AgentEvent(_))).unwrap();
        assert_eq!(message_of(&all[first]), "line 0");
    }

    /// Records appended later are found by the next catch-up; what was read
    /// is not decoded again, and a block still being written is left for later.
    #[test]
    fn a_growing_recording_is_read_where_it_grew() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let path = events_ahr_path(tmp.path(), "s");
        write(&registry, "s", 0, 10, 4);
        let mut tail = RecordingTail::default();
        tail.catch_up(&path, len(&path)).unwrap();
        let first = tail.records();

        write(&registry, "s", 10, 30, 4);
        let grown = len(&path);
        // A block cut short (its writer still appending) is not read yet.
        tail.catch_up(&path, grown - 1).unwrap();
        let before_last = tail.records();
        assert!(first <= before_last);
        tail.catch_up(&path, grown).unwrap();
        let all = AhrReader::new(&path).unwrap().read_all_records().unwrap();
        assert_eq!(tail.records(), all.len() as u64);
        assert!(before_last < tail.records());
        assert_eq!(
            tail.read(&path, first, tail.records()).unwrap(),
            all[first as usize..]
        );
    }

    /// The lifecycle folded block by block is the one read from the whole
    /// file: the latest status, and an exit recorded after it.
    #[test]
    fn the_lifecycle_is_the_whole_files() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let path = events_ahr_path(tmp.path(), "s");
        let mut tail = RecordingTail::default();
        write(&registry, "s", 0, 5, 2);
        registry
            .write_event(
                "s",
                &SessionEvent::status(SessionStatus::Running, 1_700_000_100_000),
                5,
            )
            .unwrap();
        registry.flush_session("s");
        tail.catch_up(&path, len(&path)).unwrap();
        assert_eq!(tail.lifecycle().latest_status, Some(SessionStatus::Running));
        registry
            .write_event(
                "s",
                &SessionEvent::status(SessionStatus::Completed, 1_700_000_200_000),
                6,
            )
            .unwrap();
        registry.flush_session("s");
        tail.catch_up(&path, len(&path)).unwrap();
        assert_eq!(*tail.lifecycle(), RecordedLifecycle::read(&path).unwrap());
        assert_eq!(
            tail.lifecycle().latest_status,
            Some(SessionStatus::Completed)
        );
    }

    /// A recording replaced by a shorter one is read again from its start.
    #[test]
    fn a_replaced_recording_is_read_again() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let path = events_ahr_path(tmp.path(), "s");
        write(&registry, "s", 0, 40, 5);
        let mut tail = RecordingTail::default();
        tail.catch_up(&path, len(&path)).unwrap();
        drop(registry);
        std::fs::remove_file(&path).unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        write(&registry, "s", 0, 3, 5);
        tail.catch_up(&path, len(&path)).unwrap();
        let all = AhrReader::new(&path).unwrap().read_all_records().unwrap();
        assert_eq!(tail.records(), all.len() as u64);
        assert_eq!(tail.read(&path, 0, tail.records()).unwrap(), all);
    }
}

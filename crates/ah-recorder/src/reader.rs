// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AHR file reader for replay functionality
//
// Reads compressed AHR blocks, decompresses them, and yields individual records
// for replay or analysis.

use crate::format::{AhrBlockHeader, REC_AGENT_EVENT, RecHeader, Record};
use byteorder::{ByteOrder, LittleEndian};
// use byteorder::{LittleEndian, ReadBytesExt}; // Unused
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use crate::ahr_events::*;

/// AHR reader that decompresses blocks and yields records.
///
/// Generic over the byte source `R`. The default `BufReader<File>` is the
/// legacy file reader ([`AhrReader::new`]); the SDS4 sealed-recording path
/// ([`crate::recording_seal::open_recording`]) decrypts an `AHRE` envelope in
/// memory and hands the inner `AHRC` stream back as `AhrReader<Cursor<Vec<u8>>>`,
/// so every reader method below is shared by both.
pub struct AhrReader<R = BufReader<File>> {
    file: R,
}

impl AhrReader<BufReader<File>> {
    /// Create a new AHR reader for the given file path
    pub fn new<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path)?;
        let file = BufReader::new(file);
        Ok(Self { file })
    }
}

impl<R: Read> AhrReader<R> {
    /// Create an AHR reader over an arbitrary byte source already positioned at
    /// the start of an `AHRC` block stream (e.g. an in-memory `Cursor` of an
    /// unsealed recording). Legacy file reads use [`AhrReader::new`].
    pub fn from_reader(reader: R) -> Self {
        Self { file: reader }
    }

    /// Read all timeline events from the AHR file in physical file order.
    ///
    /// Snapshot records may be appended after PTY data that follows their
    /// `pty_byte_offset`. Consumers reconstructing terminal state must use
    /// [`crate::replay_ahr_file`] or pass these events to
    /// [`crate::replay_ahr_events`] to obtain logical PTY replay order.
    pub fn read_all_events(&mut self) -> io::Result<Vec<AhrEvent>> {
        let mut events = Vec::new();

        while let Some(block_events) = self.read_next_block()? {
            events.extend(block_events);
        }

        Ok(events)
    }

    /// Read all raw records from the AHR file in file order.
    ///
    /// Unlike [`read_all_events`], this does NOT convert records to the
    /// higher-level `AhrEvent` model — every record (including snapshot
    /// blobs, manifests, marks, …) is returned verbatim. This is the
    /// shape SC8's in-VM uploader uses to forward records to the host
    /// over `POST /api/v1/sessions/{id}/recording/append`.
    pub fn read_all_records(&mut self) -> io::Result<Vec<Record>> {
        let mut records = Vec::new();
        loop {
            match self.read_block_header() {
                Ok(header) => {
                    let mut compressed = vec![0u8; header.compressed_len as usize];
                    self.file.read_exact(&mut compressed)?;
                    let decompressed =
                        self.decompress_block(&compressed, header.uncompressed_len as usize)?;
                    let mut offset = 0;
                    while offset < decompressed.len() {
                        let (record, consumed) = Record::parse_from_bytes(&decompressed[offset..])?;
                        offset += consumed;
                        records.push(record);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            }
        }
        Ok(records)
    }

    /// Visit `REC_AGENT_EVENT` records without materializing unrelated
    /// high-level replay events.
    ///
    /// The callback receives a payload slice borrowed from the current
    /// decompressed block. Callers that only need a subset of agent events can
    /// inspect `event_kind_tag` before deserializing JSON, avoiding expensive
    /// reconstruction of large tool/log payloads.
    pub fn visit_agent_event_records(
        &mut self,
        mut visit: impl FnMut(u64, u32, u8, &[u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        let mut count = 0;
        loop {
            match self.read_block_header() {
                Ok(header) => {
                    let mut compressed = vec![0u8; header.compressed_len as usize];
                    self.file.read_exact(&mut compressed)?;
                    let decompressed =
                        self.decompress_block(&compressed, header.uncompressed_len as usize)?;
                    count += self.visit_agent_event_records_in_block(&decompressed, &mut visit)?;
                }
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e),
            }
        }
        Ok(count)
    }

    /// Read the next block and return all events from it
    pub fn read_next_block(&mut self) -> io::Result<Option<Vec<AhrEvent>>> {
        // Try to read the next block header
        match self.read_block_header() {
            Ok(header) => {
                let events = self.read_block_events(&header)?;
                Ok(Some(events))
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                // End of file reached
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Read a single block header
    fn read_block_header(&mut self) -> io::Result<AhrBlockHeader> {
        AhrBlockHeader::read_from(&mut self.file)
    }

    /// Read all events from a block given its header
    fn read_block_events(&mut self, header: &AhrBlockHeader) -> io::Result<Vec<AhrEvent>> {
        // Read the compressed payload
        let mut compressed_data = vec![0u8; header.compressed_len as usize];
        self.file.read_exact(&mut compressed_data)?;

        // Decompress the data
        let decompressed =
            self.decompress_block(&compressed_data, header.uncompressed_len as usize)?;

        // Parse records from decompressed data
        self.parse_records(&decompressed)
    }

    fn visit_agent_event_records_in_block(
        &self,
        data: &[u8],
        visit: &mut impl FnMut(u64, u32, u8, &[u8]) -> io::Result<()>,
    ) -> io::Result<usize> {
        let mut count = 0;
        let mut offset = 0;

        while offset < data.len() {
            let record_start = offset;
            let mut cursor = Cursor::new(&data[offset..]);
            let header = RecHeader::read_from(&mut cursor)?;
            offset += cursor.position() as usize;

            if header.tag != REC_AGENT_EVENT {
                let (_, consumed) = Record::parse_from_bytes(&data[record_start..])?;
                if consumed == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "record parser consumed zero bytes",
                    ));
                }
                offset = record_start + consumed;
                continue;
            }

            let fixed_len = 4 + 1 + 4;
            let fixed_end = offset.checked_add(fixed_len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "agent event header overflow")
            })?;
            if fixed_end > data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated agent event fixed fields",
                ));
            }

            let event_idx = LittleEndian::read_u32(&data[offset..offset + 4]);
            let event_kind_tag = data[offset + 4];
            let payload_len = LittleEndian::read_u32(&data[offset + 5..offset + 9]) as usize;
            let payload_start = fixed_end;
            let payload_end = payload_start.checked_add(payload_len).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "agent event payload overflow")
            })?;
            if payload_end > data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated agent event payload",
                ));
            }

            visit(
                header.ts_ns,
                event_idx,
                event_kind_tag,
                &data[payload_start..payload_end],
            )?;
            count += 1;
            offset = payload_end;
        }

        Ok(count)
    }

    /// Decompress a block's data
    fn decompress_block(&self, compressed: &[u8], expected_len: usize) -> io::Result<Vec<u8>> {
        // use std::io::Write; // Unused
        let mut decompressed = Vec::with_capacity(expected_len);

        // Create Brotli decoder
        let mut decoder = brotli::Decompressor::new(compressed, 4096);

        // Read all decompressed data
        io::copy(&mut decoder, &mut decompressed)?;

        if decompressed.len() != expected_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Decompressed size mismatch: expected {}, got {}",
                    expected_len,
                    decompressed.len()
                ),
            ));
        }

        Ok(decompressed)
    }

    /// Parse records from decompressed block data
    fn parse_records(&self, data: &[u8]) -> io::Result<Vec<AhrEvent>> {
        let mut events = Vec::new();
        let mut offset = 0;

        while offset < data.len() {
            let (record, consumed) = Record::parse_from_bytes(&data[offset..])?;
            offset += consumed;

            let event = match record {
                Record::Data(rec) => AhrEvent::Data {
                    ts_ns: rec.header.ts_ns,
                    start_byte_off: rec.start_byte_off,
                    data: rec.bytes,
                },
                Record::Resize(rec) => AhrEvent::Resize {
                    ts_ns: rec.header.ts_ns,
                    cols: rec.cols,
                    rows: rec.rows,
                },
                Record::Snapshot(rec) => {
                    // Extract the expected event index before moving rec fields
                    let expected_event_idx = rec.expected_event_index();
                    let has_expected_event = rec.has_expected_event();

                    let mut snapshot = AhrSnapshot::new(rec.header.ts_ns)
                        .with_pty_byte_offset(rec.anchor_byte)
                        .with_snapshot_id(rec.snapshot_id);

                    // Set label if present
                    if !rec.label.is_empty() {
                        snapshot = snapshot.with_label(rec.label);
                    }

                    // Set expected event index if present
                    if let Some(idx) = expected_event_idx {
                        snapshot = snapshot.with_expected_event(idx);
                    }

                    // Set observed event index (always present in newer files)
                    if rec.observed_event_idx > 0 || has_expected_event {
                        snapshot = snapshot.with_observed_event(rec.observed_event_idx);
                    }

                    AhrEvent::Snapshot(snapshot)
                }
                Record::AgentEvent(agent_event) => AhrEvent::AgentEvent {
                    ts_ns: agent_event.header.ts_ns,
                    event_idx: agent_event.event_idx,
                    event_kind_tag: agent_event.event_kind_tag,
                    payload: agent_event.payload,
                },
                Record::Input(_)
                | Record::Mark(_)
                | Record::SnapshotManifest(_)
                | Record::SnapshotBlob(_)
                | Record::SnapshotIndex(_) => {
                    // Skip non-timeline records for replay/event views.
                    continue;
                }
            };

            events.push(event);
        }

        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecData};
    use crate::writer::{AhrWriter, WriterConfig};
    use tempfile::NamedTempFile;

    /// Verifies AhrReader can be created from a valid file path.
    #[test]
    fn test_ahr_reader_creation() {
        let temp_file = NamedTempFile::new().unwrap();
        let reader = AhrReader::new(temp_file.path());
        assert!(reader.is_ok());
    }

    /// Verifies AhrReader returns empty events for an empty file.
    #[test]
    fn test_empty_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let mut reader = AhrReader::new(temp_file.path()).unwrap();

        let events = reader.read_all_events();
        assert!(events.is_ok());
        assert_eq!(events.unwrap().len(), 0);
    }

    #[test]
    fn visit_agent_event_records_borrows_payloads_and_skips_non_agent_records() {
        let temp_file = NamedTempFile::new().unwrap();
        let mut writer = AhrWriter::create(temp_file.path(), WriterConfig::default()).unwrap();
        writer
            .append_record(Record::Data(RecData::new(1, 0, b"pty output".to_vec())))
            .unwrap();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                2,
                7,
                EVENT_TAG_TOOL_EXECUTION,
                vec![b'x'; 128 * 1024],
            )))
            .unwrap();
        let session_payload =
            b"{\"type\":\"status\",\"status\":\"running\",\"timestamp\":3}".to_vec();
        let session_payload_len = session_payload.len();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                3,
                8,
                EVENT_TAG_SESSION_INFO,
                session_payload,
            )))
            .unwrap();
        writer.finalize().unwrap();

        let mut reader = AhrReader::new(temp_file.path()).unwrap();
        let mut seen = Vec::new();
        let count = reader
            .visit_agent_event_records(|ts_ns, event_idx, event_kind_tag, payload| {
                seen.push((ts_ns, event_idx, event_kind_tag, payload.len()));
                Ok(())
            })
            .unwrap();

        assert_eq!(count, 2);
        assert_eq!(
            seen,
            vec![
                (2, 7, EVENT_TAG_TOOL_EXECUTION, 128 * 1024),
                (3, 8, EVENT_TAG_SESSION_INFO, session_payload_len)
            ]
        );
    }
}

/// Where one complete block of an AHR stream lies, and what it holds.
///
/// Every block of an `AHRC` stream is compressed on its own, so a reader can
/// start at any block boundary: [`AhrReader::block_at`] finds a block from its
/// offset, [`AhrReader::read_block_records`] decodes only that block. A
/// consumer that follows a growing recording keeps the offset it reached and
/// reads only what was appended since, instead of decoding the whole file
/// again (`specs/Process-Memory-Bounds.md` PMB-AREQ1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AhrBlockSpan {
    /// Byte offset of the block's header in the stream.
    pub offset: u64,
    /// Byte offset just past the block's payload, where the next block starts.
    pub end: u64,
    /// The records the block holds, as its header states.
    pub record_count: u32,
    /// The header's `uncompressed_len`: what decoding the block allocates.
    uncompressed_len: u32,
    /// The header's `compressed_len`.
    compressed_len: u32,
}

impl<R: Read + Seek> AhrReader<R> {
    /// The block whose header starts at `offset`, if the whole block lies
    /// within the first `limit` bytes of the stream.
    ///
    /// `Ok(None)` means there is no complete block there yet: `offset` is at
    /// or past `limit`, or the block's header or payload is cut short because
    /// its writer is still appending it. A later call with a larger `limit`
    /// finds it. Only the header is read.
    pub fn block_at(&mut self, offset: u64, limit: u64) -> io::Result<Option<AhrBlockSpan>> {
        if offset >= limit {
            return Ok(None);
        }
        self.file.seek(SeekFrom::Start(offset))?;
        let header = match self.read_block_header() {
            Ok(header) => header,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        };
        let end = self.file.stream_position()? + u64::from(header.compressed_len);
        if end > limit {
            return Ok(None);
        }
        Ok(Some(AhrBlockSpan {
            offset,
            end,
            record_count: header.record_count,
            uncompressed_len: header.uncompressed_len,
            compressed_len: header.compressed_len,
        }))
    }

    /// Decode the records of `block`, a span [`Self::block_at`] returned for
    /// this stream. Fails when the block does not hold the number of records
    /// its header states.
    pub fn read_block_records(&mut self, block: &AhrBlockSpan) -> io::Result<Vec<Record>> {
        let payload = block.end - u64::from(block.compressed_len);
        self.file.seek(SeekFrom::Start(payload))?;
        let mut compressed = vec![0u8; block.compressed_len as usize];
        self.file.read_exact(&mut compressed)?;
        let decompressed = self.decompress_block(&compressed, block.uncompressed_len as usize)?;
        drop(compressed);
        let mut records = Vec::with_capacity(block.record_count as usize);
        let mut offset = 0;
        while offset < decompressed.len() {
            let (record, consumed) = Record::parse_from_bytes(&decompressed[offset..])?;
            if consumed == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "record parser consumed zero bytes",
                ));
            }
            offset += consumed;
            records.push(record);
        }
        if records.len() != block.record_count as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "the block at {} states {} records and holds {}",
                    block.offset,
                    block.record_count,
                    records.len()
                ),
            ));
        }
        Ok(records)
    }
}

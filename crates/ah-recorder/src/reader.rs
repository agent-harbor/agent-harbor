// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AHR file reader for replay functionality
//
// Reads compressed AHR blocks, decompresses them, and yields individual records
// for replay or analysis.

use crate::format::{AhrBlockHeader, Record};
// use byteorder::{LittleEndian, ReadBytesExt}; // Unused
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

use crate::ahr_events::*;

/// AHR file reader that decompresses blocks and yields records
pub struct AhrReader {
    file: BufReader<File>,
}

impl AhrReader {
    /// Create a new AHR reader for the given file path
    pub fn new<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let file = File::open(path)?;
        let file = BufReader::new(file);
        Ok(Self { file })
    }

    /// Read all events from the AHR file in chronological order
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
}

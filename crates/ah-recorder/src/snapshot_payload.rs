// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS snapshot payload helpers for AHR export/import.
//!
//! These routines keep the snapshot-carrying extension separate from terminal
//! replay. M33 full-snapshot export can reuse the same manifest/blob/index
//! writer and reader by changing only blob selection.

use crate::{
    AhrBlockHeader, AhrWriter, Record, SnapshotIndexEntry, WriterConfig,
    format::{
        RecSnapshotBlob, RecSnapshotIndex, RecSnapshotManifest, decompress_stated, push_counted,
        read_stated,
    },
    now_ns,
};
use ah_rest_api_contract::AgentHarborFsManifestResponse;
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

/// One carried AgentHarborFS blob after AHR decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBlobPayload {
    pub algorithm: String,
    pub hash: String,
    pub bytes: Vec<u8>,
}

/// Snapshot payload extracted from an AHR file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AhrSnapshotPayload {
    pub manifest: AgentHarborFsManifestResponse,
    pub blobs: BTreeMap<String, SnapshotBlobPayload>,
    pub index: SnapshotPayloadIndex,
    pub read_evidence: SnapshotPayloadReadEvidence,
}

/// Hash lookup metadata from a `SNAPSHOT_INDEX` record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotPayloadIndex {
    pub entries: BTreeMap<String, SnapshotIndexEntry>,
}

/// Evidence describing how an AHR snapshot payload reader resolved blob bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotPayloadReadEvidence {
    pub used_index: bool,
    pub index_entries: usize,
    pub indexed_blob_reads: u64,
    pub linear_blob_reads: u64,
}

/// Streaming writer for one AgentHarborFS snapshot payload in an AHR file.
///
/// The writer flushes the manifest and each blob in its own AHR block. Blob
/// payload bytes are consumed one blob at a time, and the final
/// `SNAPSHOT_INDEX` is built from block offsets captured as each blob is
/// appended.
pub struct SnapshotPayloadWriter {
    writer: AhrWriter,
    ts_ns: u64,
    index_entries: Vec<SnapshotIndexEntry>,
    manifest_written: bool,
}

impl SnapshotPayloadWriter {
    pub fn create(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            writer: AhrWriter::create(path, WriterConfig::default())?,
            ts_ns: now_ns(),
            index_entries: Vec::new(),
            manifest_written: false,
        })
    }

    pub fn open_append(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            writer: AhrWriter::open_append(path, WriterConfig::default())?,
            ts_ns: now_ns(),
            index_entries: Vec::new(),
            manifest_written: false,
        })
    }

    pub fn append_manifest(&mut self, manifest: &AgentHarborFsManifestResponse) -> Result<()> {
        if self.manifest_written {
            bail!("snapshot manifest has already been written to this payload");
        }
        let manifest_json = serde_json::to_vec(manifest)
            .context("failed to encode AgentHarborFS manifest for AHR")?;
        self.writer
            .append_record_sync(Record::SnapshotManifest(RecSnapshotManifest::new(
                self.ts_ns,
                manifest_json,
            )))?;
        self.manifest_written = true;
        Ok(())
    }

    pub fn append_blob(&mut self, blob: SnapshotBlobPayload) -> Result<SnapshotIndexEntry> {
        if !self.manifest_written {
            bail!("snapshot manifest must be written before snapshot blobs");
        }
        let hash = blob.hash.clone();
        let record = Record::SnapshotBlob(RecSnapshotBlob::new(
            self.ts_ns.saturating_add(self.index_entries.len() as u64 + 1),
            blob.algorithm,
            blob.hash,
            false,
            blob.bytes.len() as u64,
            blob.bytes.len() as u64,
            blob.bytes,
        ));
        let block_offset = self.writer.append_record_sync_with_location(record)?;
        let entry = SnapshotIndexEntry {
            hash,
            block_offset,
            record_index: 0,
        };
        self.index_entries.push(entry.clone());
        Ok(entry)
    }

    pub fn pending_uncompressed_size(&self) -> usize {
        self.writer.pending_uncompressed_size()
    }

    pub fn finish(mut self) -> Result<SnapshotPayloadIndex> {
        if !self.manifest_written {
            bail!("snapshot manifest was not written");
        }
        let index = SnapshotPayloadIndex {
            entries: self
                .index_entries
                .iter()
                .map(|entry| (entry.hash.clone(), entry.clone()))
                .collect(),
        };
        self.writer.append_record_sync(Record::SnapshotIndex(RecSnapshotIndex::new(
            self.ts_ns.saturating_add(self.index_entries.len() as u64 + 2),
            self.index_entries,
        )))?;
        self.writer.finalize()?;
        Ok(index)
    }
}

/// Append one manifest plus selected CAS blobs to an AHR file.
pub fn append_snapshot_payload(
    path: &Path,
    manifest: &AgentHarborFsManifestResponse,
    blobs: Vec<SnapshotBlobPayload>,
) -> Result<SnapshotPayloadIndex> {
    let mut writer = if path.exists() && path.metadata().map(|meta| meta.len()).unwrap_or(0) > 0 {
        SnapshotPayloadWriter::open_append(path)?
    } else {
        SnapshotPayloadWriter::create(path)?
    };
    writer.append_manifest(manifest)?;
    for blob in blobs {
        writer.append_blob(blob)?;
    }
    writer.finish()
}

/// Append one manifest plus selected CAS blobs to an AHR file without
/// collecting all blob payloads before the first write.
pub fn append_snapshot_payload_streaming<I>(
    path: &Path,
    manifest: &AgentHarborFsManifestResponse,
    blobs: I,
) -> Result<SnapshotPayloadIndex>
where
    I: IntoIterator<Item = SnapshotBlobPayload>,
{
    let mut writer = if path.exists() && path.metadata().map(|meta| meta.len()).unwrap_or(0) > 0 {
        SnapshotPayloadWriter::open_append(path)?
    } else {
        SnapshotPayloadWriter::create(path)?
    };
    writer.append_manifest(manifest)?;
    for blob in blobs {
        writer.append_blob(blob)?;
    }
    writer.finish()
}

/// Read snapshot-carrying records from an AHR file.
pub struct AhrSnapshotPayloadReader {
    path: std::path::PathBuf,
}

impl AhrSnapshotPayloadReader {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn read_payload(&self) -> Result<Option<AhrSnapshotPayload>> {
        let file = File::open(&self.path)
            .with_context(|| format!("failed to open AHR file '{}'", self.path.display()))?;
        let mut reader = BufReader::new(file);
        let mut manifest = None;
        let mut index = SnapshotPayloadIndex::default();

        loop {
            let block_offset =
                reader.stream_position().context("failed to query AHR reader offset")?;
            let header = match AhrBlockHeader::read_from(&mut reader) {
                Ok(header) => header,
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(err) => return Err(err).context("failed to read AHR block header"),
            };
            let records = read_block_records(&mut reader, &header)
                .with_context(|| format!("failed to read AHR block at offset {block_offset}"))?;
            for record in records {
                match record {
                    Record::SnapshotManifest(record) => {
                        let decoded: AgentHarborFsManifestResponse =
                            serde_json::from_slice(&record.json)
                                .context("failed to decode AgentHarborFS manifest from AHR")?;
                        manifest = Some(decoded);
                    }
                    Record::SnapshotBlob(_record) => {
                        // Blob bytes are resolved after the first pass from
                        // SNAPSHOT_INDEX offsets when present. This avoids
                        // building a scan-time blob map and gives imports a
                        // single indexed lookup per carried blob.
                    }
                    Record::SnapshotIndex(record) => {
                        index.entries = record
                            .entries
                            .into_iter()
                            .map(|entry| (entry.hash.clone(), entry))
                            .collect();
                    }
                    _ => {}
                }
            }
        }

        let Some(manifest) = manifest else {
            return Ok(None);
        };
        let (blobs, read_evidence) = if index.entries.is_empty() {
            let blobs = self.read_blobs_linear()?;
            let read_evidence = SnapshotPayloadReadEvidence {
                used_index: false,
                index_entries: 0,
                indexed_blob_reads: 0,
                linear_blob_reads: blobs.len() as u64,
            };
            (blobs, read_evidence)
        } else {
            let mut blobs = BTreeMap::new();
            for entry in index.entries.values() {
                let blob = self.read_indexed_blob(entry)?;
                blobs.insert(blob.hash.clone(), blob);
            }
            let read_evidence = SnapshotPayloadReadEvidence {
                used_index: true,
                index_entries: index.entries.len(),
                indexed_blob_reads: blobs.len() as u64,
                linear_blob_reads: 0,
            };
            (blobs, read_evidence)
        };
        Ok(Some(AhrSnapshotPayload {
            manifest,
            blobs,
            index,
            read_evidence,
        }))
    }

    fn read_indexed_blob(&self, entry: &SnapshotIndexEntry) -> Result<SnapshotBlobPayload> {
        let mut file = File::open(&self.path)
            .with_context(|| format!("failed to open AHR file '{}'", self.path.display()))?;
        file.seek(SeekFrom::Start(entry.block_offset)).with_context(|| {
            format!("failed to seek to AHR block offset {}", entry.block_offset)
        })?;
        let header = AhrBlockHeader::read_from(&mut file).with_context(|| {
            format!("failed to read indexed AHR block at {}", entry.block_offset)
        })?;
        let records = read_block_records(&mut file, &header).with_context(|| {
            format!(
                "failed to decode indexed AHR block at {}",
                entry.block_offset
            )
        })?;

        if let Some(Record::SnapshotBlob(record)) = records.get(entry.record_index as usize) {
            if record.hash == entry.hash {
                return decode_blob_record(record.clone());
            }
        }

        for record in records {
            if let Record::SnapshotBlob(record) = record {
                if record.hash == entry.hash {
                    return decode_blob_record(record);
                }
            }
        }
        bail!(
            "SNAPSHOT_INDEX entry for blob '{}' points at block {} but the blob was not found",
            entry.hash,
            entry.block_offset
        )
    }

    fn read_blobs_linear(&self) -> Result<BTreeMap<String, SnapshotBlobPayload>> {
        let file = File::open(&self.path)
            .with_context(|| format!("failed to open AHR file '{}'", self.path.display()))?;
        let mut reader = BufReader::new(file);
        let mut blobs = BTreeMap::new();
        loop {
            let block_offset =
                reader.stream_position().context("failed to query AHR reader offset")?;
            let header = match AhrBlockHeader::read_from(&mut reader) {
                Ok(header) => header,
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(err) => return Err(err).context("failed to read AHR block header"),
            };
            let records = read_block_records(&mut reader, &header)
                .with_context(|| format!("failed to read AHR block at offset {block_offset}"))?;
            for record in records {
                if let Record::SnapshotBlob(record) = record {
                    let blob = decode_blob_record(record)?;
                    blobs.insert(blob.hash.clone(), blob);
                }
            }
        }
        Ok(blobs)
    }
}

/// The records of the block whose `header` was just read from `reader`. The
/// payload is read and decoded within the lengths the header states, with
/// memory following the bytes that arrive and the decoder produces
/// (`format::read_stated`, `format::decompress_stated`), never the header.
fn read_block_records<R: Read>(reader: &mut R, header: &AhrBlockHeader) -> io::Result<Vec<Record>> {
    let compressed = read_stated(
        reader,
        "block compressed_len",
        u64::from(header.compressed_len),
    )?;
    let decompressed = decompress_stated(
        &compressed,
        "block uncompressed_len",
        u64::from(header.uncompressed_len),
    )?;
    drop(compressed);

    let mut records = Vec::new();
    let mut offset = 0usize;
    while offset < decompressed.len() {
        let (record, consumed) = Record::parse_from_bytes(&decompressed[offset..])?;
        offset += consumed;
        push_counted(
            &mut records,
            record,
            "block record_count",
            u64::from(header.record_count),
        )?;
    }
    Ok(records)
}

fn decode_blob_record(record: RecSnapshotBlob) -> Result<SnapshotBlobPayload> {
    let bytes = if record.compressed {
        // Decoded to the `uncompressed_size` the record states and no
        // further: a payload that decodes to more is refused once it passes
        // that, not after it decoded in full.
        decompress_stated(
            &record.bytes,
            "SNAPSHOT_BLOB uncompressed_size",
            record.uncompressed_size,
        )
        .with_context(|| {
            format!(
                "failed to decompress snapshot blob '{}' payload",
                record.hash
            )
        })?
    } else {
        record.bytes
    };
    if bytes.len() as u64 != record.uncompressed_size {
        bail!(
            "snapshot blob '{}' size mismatch: expected {}, got {}",
            record.hash,
            record.uncompressed_size,
            bytes.len()
        );
    }
    Ok(SnapshotBlobPayload {
        algorithm: record.algorithm,
        hash: record.hash,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{AgentHarborFsManifestEntry, AgentHarborFsManifestEntryKind};

    fn manifest() -> AgentHarborFsManifestResponse {
        AgentHarborFsManifestResponse {
            version: 1,
            source_kind: "branch".to_string(),
            source_id: "branch-1".to_string(),
            snapshot_id: "snapshot-1".to_string(),
            algorithm: "b3".to_string(),
            manifest_hash: "manifest-hash".to_string(),
            entries: vec![AgentHarborFsManifestEntry {
                path: "src/lib.rs".to_string(),
                kind: AgentHarborFsManifestEntryKind::File,
                hash: "abc123".to_string(),
                size: 5,
                mode: 0o100644,
                uid: None,
                gid: None,
                mtime_nanos: None,
            }],
            total_entries: 1,
            next_cursor: None,
        }
    }

    #[test]
    fn snapshot_payload_round_trip_preserves_manifest_blobs_and_index() -> Result<()> {
        let temp = tempfile::NamedTempFile::new()?;
        let blob = SnapshotBlobPayload {
            algorithm: "b3".to_string(),
            hash: "abc123".to_string(),
            bytes: b"hello".to_vec(),
        };
        let written_index = append_snapshot_payload(temp.path(), &manifest(), vec![blob.clone()])?;
        assert!(written_index.entries.contains_key("abc123"));

        let payload = AhrSnapshotPayloadReader::new(temp.path())
            .read_payload()?
            .expect("snapshot payload");
        assert_eq!(payload.manifest, manifest());
        assert_eq!(payload.blobs.get("abc123"), Some(&blob));
        assert!(payload.index.entries.contains_key("abc123"));
        assert!(payload.read_evidence.used_index);
        assert_eq!(payload.read_evidence.indexed_blob_reads, 1);
        assert_eq!(payload.read_evidence.linear_blob_reads, 0);
        Ok(())
    }

    #[test]
    fn streaming_payload_writer_flushes_each_blob_before_next_append() -> Result<()> {
        let temp = tempfile::NamedTempFile::new()?;
        let mut writer = SnapshotPayloadWriter::create(temp.path())?;
        writer.append_manifest(&manifest())?;
        assert_eq!(writer.pending_uncompressed_size(), 0);

        let mut expected = BTreeMap::new();
        for seed in 0..3u8 {
            let bytes = vec![seed; 2 * 1024 * 1024];
            let hash = format!("streaming-test-{seed}");
            expected.insert(hash.clone(), bytes.clone());
            writer.append_blob(SnapshotBlobPayload {
                algorithm: "b3".to_string(),
                hash,
                bytes,
            })?;
            assert_eq!(
                writer.pending_uncompressed_size(),
                0,
                "streaming writer must not retain previously appended blob payloads"
            );
        }
        let index = writer.finish()?;
        assert_eq!(index.entries.len(), expected.len());

        let payload = AhrSnapshotPayloadReader::new(temp.path())
            .read_payload()?
            .expect("snapshot payload");
        assert_eq!(payload.blobs.len(), expected.len());
        for (hash, bytes) in expected {
            assert_eq!(
                payload.blobs.get(&hash).map(|blob| &blob.bytes),
                Some(&bytes)
            );
        }
        Ok(())
    }

    #[test]
    fn streaming_payload_helper_writes_blob_before_requesting_next_blob() -> Result<()> {
        struct Probe {
            path: std::path::PathBuf,
            next: u8,
        }

        impl Iterator for Probe {
            type Item = SnapshotBlobPayload;

            fn next(&mut self) -> Option<Self::Item> {
                if self.next == 1 {
                    let payload = AhrSnapshotPayloadReader::new(&self.path)
                        .read_payload()
                        .expect("read partial payload")
                        .expect("manifest should already be written");
                    assert!(
                        payload.blobs.contains_key("streaming-probe-0"),
                        "streaming helper must persist the first blob before requesting the next blob"
                    );
                }
                if self.next >= 2 {
                    return None;
                }
                let seed = self.next;
                self.next += 1;
                Some(SnapshotBlobPayload {
                    algorithm: "b3".to_string(),
                    hash: format!("streaming-probe-{seed}"),
                    bytes: vec![seed; 1024 * 1024],
                })
            }
        }

        let temp = tempfile::NamedTempFile::new()?;
        let index = append_snapshot_payload_streaming(
            temp.path(),
            &manifest(),
            Probe {
                path: temp.path().to_path_buf(),
                next: 0,
            },
        )?;
        assert_eq!(index.entries.len(), 2);
        Ok(())
    }
}

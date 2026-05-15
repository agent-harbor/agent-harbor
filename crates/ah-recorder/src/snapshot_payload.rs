// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentFS snapshot payload helpers for AHR export/import.
//!
//! These routines keep the snapshot-carrying extension separate from terminal
//! replay. M33 full-snapshot export can reuse the same manifest/blob/index
//! writer and reader by changing only blob selection.

use crate::{
    AhrBlockHeader, AhrWriter, Record, SnapshotIndexEntry, WriterConfig,
    format::{RecSnapshotBlob, RecSnapshotIndex, RecSnapshotManifest},
    now_ns,
};
use ah_rest_api_contract::AgentFsManifestResponse;
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, Read, Seek},
    path::Path,
};

/// One carried AgentFS blob after AHR decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotBlobPayload {
    pub algorithm: String,
    pub hash: String,
    pub bytes: Vec<u8>,
}

/// Snapshot payload extracted from an AHR file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AhrSnapshotPayload {
    pub manifest: AgentFsManifestResponse,
    pub blobs: BTreeMap<String, SnapshotBlobPayload>,
    pub index: SnapshotPayloadIndex,
}

/// Hash lookup metadata from a `SNAPSHOT_INDEX` record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotPayloadIndex {
    pub entries: BTreeMap<String, SnapshotIndexEntry>,
}

/// Append one manifest plus selected CAS blobs to an AHR file.
pub fn append_snapshot_payload(
    path: &Path,
    manifest: &AgentFsManifestResponse,
    blobs: Vec<SnapshotBlobPayload>,
) -> Result<SnapshotPayloadIndex> {
    let mut writer = if path.exists() && path.metadata().map(|meta| meta.len()).unwrap_or(0) > 0 {
        AhrWriter::open_append(path, WriterConfig::default())?
    } else {
        AhrWriter::create(path, WriterConfig::default())?
    };

    let ts = now_ns();
    let manifest_json =
        serde_json::to_vec(manifest).context("failed to encode AgentFS manifest for AHR")?;
    writer.append_record_sync(Record::SnapshotManifest(RecSnapshotManifest::new(
        ts,
        manifest_json,
    )))?;

    let mut index_entries = Vec::new();
    for (record_index, blob) in blobs.into_iter().enumerate() {
        let record = Record::SnapshotBlob(RecSnapshotBlob::new(
            ts.saturating_add(record_index as u64 + 1),
            blob.algorithm,
            blob.hash.clone(),
            false,
            blob.bytes.len() as u64,
            blob.bytes.len() as u64,
            blob.bytes,
        ));
        let block_offset = writer.append_record_sync_with_location(record)?;
        index_entries.push(SnapshotIndexEntry {
            hash: blob.hash,
            block_offset,
            record_index: record_index as u32,
        });
    }

    let index = SnapshotPayloadIndex {
        entries: index_entries.iter().map(|entry| (entry.hash.clone(), entry.clone())).collect(),
    };
    writer.append_record_sync(Record::SnapshotIndex(RecSnapshotIndex::new(
        ts.saturating_add(index.entries.len() as u64 + 2),
        index_entries,
    )))?;
    writer.finalize()?;
    Ok(index)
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
        let mut blobs = BTreeMap::new();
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
                        let decoded: AgentFsManifestResponse = serde_json::from_slice(&record.json)
                            .context("failed to decode AgentFS manifest from AHR")?;
                        manifest = Some(decoded);
                    }
                    Record::SnapshotBlob(record) => {
                        let bytes = if record.compressed {
                            decompress_blob(&record.bytes, record.uncompressed_size as usize)?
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
                        blobs.insert(
                            record.hash.clone(),
                            SnapshotBlobPayload {
                                algorithm: record.algorithm,
                                hash: record.hash,
                                bytes,
                            },
                        );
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
        Ok(Some(AhrSnapshotPayload {
            manifest,
            blobs,
            index,
        }))
    }
}

fn read_block_records<R: Read>(reader: &mut R, header: &AhrBlockHeader) -> io::Result<Vec<Record>> {
    let mut compressed = vec![0u8; header.compressed_len as usize];
    reader.read_exact(&mut compressed)?;
    let mut decompressed = Vec::with_capacity(header.uncompressed_len as usize);
    let mut decoder = brotli::Decompressor::new(&compressed[..], 4096);
    io::copy(&mut decoder, &mut decompressed)?;
    if decompressed.len() != header.uncompressed_len as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "decompressed size mismatch: expected {}, got {}",
                header.uncompressed_len,
                decompressed.len()
            ),
        ));
    }

    let mut records = Vec::new();
    let mut offset = 0usize;
    while offset < decompressed.len() {
        let (record, consumed) = Record::parse_from_bytes(&decompressed[offset..])?;
        offset += consumed;
        records.push(record);
    }
    Ok(records)
}

fn decompress_blob(bytes: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut decoder = brotli::Decompressor::new(bytes, 4096);
    io::copy(&mut decoder, &mut out).context("failed to decompress snapshot blob payload")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{AgentFsManifestEntry, AgentFsManifestEntryKind};

    fn manifest() -> AgentFsManifestResponse {
        AgentFsManifestResponse {
            version: 1,
            source_kind: "branch".to_string(),
            source_id: "branch-1".to_string(),
            snapshot_id: "snapshot-1".to_string(),
            algorithm: "b3".to_string(),
            manifest_hash: "manifest-hash".to_string(),
            entries: vec![AgentFsManifestEntry {
                path: "src/lib.rs".to_string(),
                kind: AgentFsManifestEntryKind::File,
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
        Ok(())
    }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unpacked static directory and portable single-file `.ahrc` (`AHCR` v1)
//! container writer, range-addressable reader, and integrity validator.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §4.5.
//!
//! # `.ahrc` (`AHCR` v1) Container Layout
//!
//! ```text
//! Offset 0..24: Header (24 bytes, little-endian)
//!   magic: [u8; 4] = b"AHCR"
//!   version: u16 = 1
//!   flags: u16 (bit 0 = toc_gzip_compressed)
//!   toc_offset: u64
//!   toc_length: u64
//!
//! Offset 4096..: Contiguous compressed chunk blobs (each 4 KiB-aligned):
//!   - All session throughput series blobs (`chunks/throughput/{id}.bin`)
//!   - All session `AHCF` frame chunk blobs (`chunks/frames/{chunk_id}.ahcf`)
//!   - `replay-manifest.json` (carrying exact `container_offset`/`container_length`)
//!
//! Offset `toc_offset` (4 KiB-aligned): Trailer TOC JSON
//!   {
//!     "version": 1,
//!     "manifest_offset": u64,
//!     "manifest_length": u64,
//!     "manifest_sha256": "...",
//!     "entries": { "<rel_path>": { "offset": u64, "length": u64, "sha256": "..." } }
//!   }
//! ```

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ahcf::AhcfChunk;
use crate::manifest::{
    ContainerMode, MANIFEST_SCHEMA_VERSION, ReplayManifest, ThroughputSeries,
    serialize_manifest_json,
};

/// Magic bytes for a single-file `.ahrc` container (`AHCR`, distinct from per-block `AHRC`).
pub const AHCR_MAGIC: [u8; 4] = *b"AHCR";

/// Current `.ahrc` container format version.
pub const AHCR_VERSION: u16 = 1;

/// Fixed `.ahrc` header length in bytes.
pub const AHCR_HEADER_SIZE: usize = 24;

/// Chunk alignment boundary in `.ahrc` containers (4 KiB).
pub const AHCR_CHUNK_ALIGN: u64 = 4096;

/// Header flag: trailer TOC JSON is gzip-compressed.
pub const AHCR_FLAG_TOC_GZIP: u16 = 1 << 0;

/// Parsed 24-byte `AHCR` v1 container header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AhcrHeader {
    pub version: u16,
    pub flags: u16,
    pub toc_offset: u64,
    pub toc_length: u64,
}

/// One chunk entry in the `.ahrc` trailer TOC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AhrcTocEntry {
    pub offset: u64,
    pub length: u64,
    pub sha256: String,
}

/// Trailer Table of Contents appended at the end of a `.ahrc` container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AhrcToc {
    pub version: u16,
    pub manifest_offset: u64,
    pub manifest_length: u64,
    pub manifest_sha256: String,
    pub entries: BTreeMap<String, AhrcTocEntry>,
}

/// In-memory assembled replay bundle assets ready to write as a directory or `.ahrc` file.
#[derive(Debug, Clone)]
pub struct AssembledBundle {
    pub manifest: ReplayManifest,
    /// Map from relative asset path (e.g. `chunks/frames/...ahcf`, `chunks/throughput/...bin`)
    /// to exact raw/compressed payload bytes.
    pub assets: BTreeMap<String, Vec<u8>>,
}

/// Validation report returned by [`validate_bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleValidationReport {
    pub mode: ContainerMode,
    pub session_count: usize,
    pub frame_chunk_count: usize,
    pub throughput_series_count: usize,
    pub total_keyframes: u64,
    pub total_deltas: u64,
    pub manifest_sha256: String,
}

/// Errors encountered while writing, reading, or validating a replay bundle.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("range read error: {0}")]
    RangeIo(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid AHCR header: {0}")]
    InvalidHeader(String),
    #[error("manifest validation failed: {0}")]
    InvalidManifest(String),
    #[error("missing asset `{0}`")]
    MissingAsset(String),
    #[error("SHA-256 mismatch for `{asset}`: expected {expected}, got {actual}")]
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },
    #[error("chunk `{chunk}` failed AHCF verification: {detail}")]
    InvalidChunk { chunk: String, detail: String },
}

/// Write an [`AssembledBundle`] as an unpacked static directory (`replay-manifest.json`
/// + `chunks/frames/*.ahcf` + `chunks/throughput/*.bin`).
pub fn write_directory_bundle(
    bundle: &AssembledBundle,
    out_dir: &Path,
) -> Result<ReplayManifest, BundleError> {
    fs::create_dir_all(out_dir).map_err(|source| BundleError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;

    let mut manifest = bundle.manifest.clone();
    manifest.container.mode = ContainerMode::Directory;
    for sess in &mut manifest.sessions {
        for chunk in &mut sess.frame_chunks {
            chunk.container_offset = 0;
        }
    }

    for (rel_path, bytes) in &bundle.assets {
        let dest = out_dir.join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|source| BundleError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::write(&dest, bytes).map_err(|source| BundleError::Io { path: dest, source })?;
    }

    let manifest_bytes = serialize_manifest_json(&manifest)?;
    let manifest_path = out_dir.join("replay-manifest.json");
    fs::write(&manifest_path, &manifest_bytes).map_err(|source| BundleError::Io {
        path: manifest_path,
        source,
    })?;

    Ok(manifest)
}

/// Write an [`AssembledBundle`] as a single portable 4 KiB-aligned `.ahrc`
/// (`AHCR` v1) container file designed for HTTP `Range` streaming.
pub fn write_ahrc_bundle(
    bundle: &AssembledBundle,
    out_path: &Path,
) -> Result<ReplayManifest, BundleError> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| BundleError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }

    let mut file = File::create(out_path).map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;

    // Write placeholder 24-byte header; patched once TOC offset & length are known.
    file.write_all(&[0u8; AHCR_HEADER_SIZE]).map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;
    let mut cursor: u64 = AHCR_HEADER_SIZE as u64;

    let mut entries: BTreeMap<String, AhrcTocEntry> = BTreeMap::new();

    // Write all chunk blobs in deterministic sorted path order, each aligned to 4 KiB.
    for (rel_path, bytes) in &bundle.assets {
        cursor = pad_to_alignment(&mut file, cursor, AHCR_CHUNK_ALIGN).map_err(|source| {
            BundleError::Io {
                path: out_path.to_path_buf(),
                source,
            }
        })?;
        debug_assert_eq!(cursor % AHCR_CHUNK_ALIGN, 0);
        let offset = cursor;
        file.write_all(bytes).map_err(|source| BundleError::Io {
            path: out_path.to_path_buf(),
            source,
        })?;
        cursor += bytes.len() as u64;
        entries.insert(
            rel_path.clone(),
            AhrcTocEntry {
                offset,
                length: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(bytes)),
            },
        );
    }

    // Build single-file manifest with exact container_offset & container_length.
    let mut manifest = bundle.manifest.clone();
    manifest.container.mode = ContainerMode::SingleFile;
    for sess in &mut manifest.sessions {
        for chunk in &mut sess.frame_chunks {
            let entry = entries
                .get(&chunk.path)
                .ok_or_else(|| BundleError::MissingAsset(chunk.path.clone()))?;
            chunk.container_offset = entry.offset;
            chunk.container_length = entry.length;
        }
    }

    // Write manifest at next 4 KiB boundary.
    cursor = pad_to_alignment(&mut file, cursor, AHCR_CHUNK_ALIGN).map_err(|source| {
        BundleError::Io {
            path: out_path.to_path_buf(),
            source,
        }
    })?;
    let manifest_offset = cursor;
    let manifest_bytes = serialize_manifest_json(&manifest)?;
    let manifest_sha256 = hex::encode(Sha256::digest(&manifest_bytes));
    file.write_all(&manifest_bytes).map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;
    cursor += manifest_bytes.len() as u64;

    // Write trailer TOC at next 4 KiB boundary.
    cursor = pad_to_alignment(&mut file, cursor, AHCR_CHUNK_ALIGN).map_err(|source| {
        BundleError::Io {
            path: out_path.to_path_buf(),
            source,
        }
    })?;
    let toc_offset = cursor;
    let toc = AhrcToc {
        version: AHCR_VERSION,
        manifest_offset,
        manifest_length: manifest_bytes.len() as u64,
        manifest_sha256,
        entries,
    };
    let toc_bytes = serde_json::to_vec(&toc)?;
    let toc_length = toc_bytes.len() as u64;
    file.write_all(&toc_bytes).map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;

    // Seek back to 0 and write the final 24-byte AHCR header.
    file.seek(SeekFrom::Start(0)).map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;
    let mut hdr = Vec::with_capacity(AHCR_HEADER_SIZE);
    hdr.extend_from_slice(&AHCR_MAGIC);
    hdr.write_u16::<LittleEndian>(AHCR_VERSION).unwrap();
    hdr.write_u16::<LittleEndian>(0u16).unwrap();
    hdr.write_u64::<LittleEndian>(toc_offset).unwrap();
    hdr.write_u64::<LittleEndian>(toc_length).unwrap();
    debug_assert_eq!(hdr.len(), AHCR_HEADER_SIZE);
    file.write_all(&hdr).map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;
    file.flush().map_err(|source| BundleError::Io {
        path: out_path.to_path_buf(),
        source,
    })?;

    Ok(manifest)
}

fn pad_to_alignment<W: Write>(w: &mut W, cursor: u64, align: u64) -> io::Result<u64> {
    let rem = cursor % align;
    if rem == 0 {
        return Ok(cursor);
    }
    let pad = (align - rem) as usize;
    const ZEROS: [u8; 4096] = [0u8; 4096];
    let mut left = pad;
    while left > 0 {
        let take = left.min(ZEROS.len());
        w.write_all(&ZEROS[..take])?;
        left -= take;
    }
    Ok(cursor + pad as u64)
}

/// Abstract HTTP `Range`-style byte-range reader for `.ahrc` containers.
pub trait ByteRangeSource {
    /// Read exactly `length` bytes starting at `offset`.
    fn read_range(&self, offset: u64, length: u64) -> io::Result<Vec<u8>>;
}

/// In-memory slice [`ByteRangeSource`] (models HTTP `Range` requests in tests).
pub struct SliceRangeSource<'a>(pub &'a [u8]);

impl ByteRangeSource for SliceRangeSource<'_> {
    fn read_range(&self, offset: u64, length: u64) -> io::Result<Vec<u8>> {
        let start = usize::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        let len = usize::try_from(length)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "length overflow"))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "range overflow"))?;
        if end > self.0.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("range {start}..{end} out of bounds (len={})", self.0.len()),
            ));
        }
        Ok(self.0[start..end].to_vec())
    }
}

/// File-backed [`ByteRangeSource`] performing only targeted seeks + reads.
pub struct FileRangeSource {
    path: PathBuf,
}

impl FileRangeSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl ByteRangeSource for FileRangeSource {
    fn read_range(&self, offset: u64, length: u64) -> io::Result<Vec<u8>> {
        let mut f = File::open(&self.path)?;
        f.seek(SeekFrom::Start(offset))?;
        let len = usize::try_from(length)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "length overflow"))?;
        let mut buf = vec![0u8; len];
        f.read_exact(&mut buf)?;
        Ok(buf)
    }
}

/// Range-addressable `.ahrc` (`AHCR` v1) reader.
pub struct AhrcReader<S: ByteRangeSource> {
    source: S,
    header: AhcrHeader,
    toc: AhrcToc,
    manifest: ReplayManifest,
}

impl AhrcReader<FileRangeSource> {
    /// Open a `.ahrc` file on disk using range-only reads.
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, BundleError> {
        Self::open(FileRangeSource::new(path.as_ref()))
    }
}

impl<S: ByteRangeSource> AhrcReader<S> {
    /// Open a `.ahrc` container from any [`ByteRangeSource`] using the exact
    /// HTTP-Range protocol:
    /// 1. `read_range(0, 24)` -> `AHCR` header
    /// 2. `read_range(toc_offset, toc_length)` -> `AhrcToc`
    /// 3. `read_range(manifest_offset, manifest_length)` -> `ReplayManifest`
    pub fn open(source: S) -> Result<Self, BundleError> {
        let hdr_bytes = source.read_range(0, AHCR_HEADER_SIZE as u64)?;
        let header = parse_ahcr_header(&hdr_bytes)?;

        let toc_raw = source.read_range(header.toc_offset, header.toc_length)?;
        let toc_json_bytes = if header.flags & AHCR_FLAG_TOC_GZIP != 0 {
            let mut dec = GzDecoder::new(Cursor::new(&toc_raw));
            let mut out = Vec::new();
            dec.read_to_end(&mut out)?;
            out
        } else {
            toc_raw
        };
        let toc: AhrcToc = serde_json::from_slice(&toc_json_bytes)?;

        let manifest_bytes = source.read_range(toc.manifest_offset, toc.manifest_length)?;
        let actual_manifest_sha = hex::encode(Sha256::digest(&manifest_bytes));
        if actual_manifest_sha != toc.manifest_sha256 {
            return Err(BundleError::ChecksumMismatch {
                asset: "replay-manifest.json".to_owned(),
                expected: toc.manifest_sha256,
                actual: actual_manifest_sha,
            });
        }
        let manifest: ReplayManifest = serde_json::from_slice(&manifest_bytes)?;

        Ok(Self {
            source,
            header,
            toc,
            manifest,
        })
    }

    pub fn header(&self) -> AhcrHeader {
        self.header
    }

    pub fn toc(&self) -> &AhrcToc {
        &self.toc
    }

    pub fn manifest(&self) -> &ReplayManifest {
        &self.manifest
    }

    /// Fetch raw/compressed asset bytes by relative path using a single range read
    /// and verify its SHA-256 digest against the TOC.
    pub fn read_asset(&self, rel_path: &str) -> Result<Vec<u8>, BundleError> {
        let entry = self
            .toc
            .entries
            .get(rel_path)
            .ok_or_else(|| BundleError::MissingAsset(rel_path.to_owned()))?;
        let bytes = self.source.read_range(entry.offset, entry.length)?;
        let actual = hex::encode(Sha256::digest(&bytes));
        if actual != entry.sha256 {
            return Err(BundleError::ChecksumMismatch {
                asset: rel_path.to_owned(),
                expected: entry.sha256.clone(),
                actual,
            });
        }
        Ok(bytes)
    }

    /// Fetch, verify, decompress, and parse an `AHCF` frame chunk by relative path.
    pub fn read_frame_chunk(&self, rel_path: &str) -> Result<AhcfChunk, BundleError> {
        let bytes = self.read_asset(rel_path)?;
        AhcfChunk::from_compressed(&bytes, self.manifest.container.compression).map_err(|e| {
            BundleError::InvalidChunk {
                chunk: rel_path.to_owned(),
                detail: e.to_string(),
            }
        })
    }

    /// Fetch, verify, and decode a session's Far-LOD throughput series.
    pub fn read_throughput_series(&self, rel_path: &str) -> Result<ThroughputSeries, BundleError> {
        let bytes = self.read_asset(rel_path)?;
        ThroughputSeries::decode(&bytes).map_err(|e| BundleError::InvalidChunk {
            chunk: rel_path.to_owned(),
            detail: e.to_string(),
        })
    }
}

/// Parse a 24-byte `AHCR` v1 container header.
pub fn parse_ahcr_header(bytes: &[u8]) -> Result<AhcrHeader, BundleError> {
    if bytes.len() < AHCR_HEADER_SIZE {
        return Err(BundleError::InvalidHeader(format!(
            "expected {AHCR_HEADER_SIZE} bytes, got {}",
            bytes.len()
        )));
    }
    let mut cur = Cursor::new(bytes);
    let mut magic = [0u8; 4];
    cur.read_exact(&mut magic)?;
    if magic != AHCR_MAGIC {
        return Err(BundleError::InvalidHeader(format!(
            "expected AHCR magic, got {magic:02x?}"
        )));
    }
    let version = cur.read_u16::<LittleEndian>()?;
    if version != AHCR_VERSION {
        return Err(BundleError::InvalidHeader(format!(
            "unsupported AHCR version {version}"
        )));
    }
    let flags = cur.read_u16::<LittleEndian>()?;
    let toc_offset = cur.read_u64::<LittleEndian>()?;
    let toc_length = cur.read_u64::<LittleEndian>()?;
    Ok(AhcrHeader {
        version,
        flags,
        toc_offset,
        toc_length,
    })
}

/// Validate either an unpacked directory bundle or a single-file `.ahrc` container.
///
/// Checks manifest schema, time range invariants, 4 KiB chunk alignment (for
/// `.ahrc`), SHA-256 digests of every frame chunk and throughput series, and
/// structural integrity of every `AHCF` frame chunk.
pub fn validate_bundle(path: &Path) -> Result<BundleValidationReport, BundleError> {
    if path.is_dir() {
        validate_directory_bundle(path)
    } else if path.is_file() {
        validate_ahrc_bundle(path)
    } else {
        Err(BundleError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(io::ErrorKind::NotFound, "bundle path not found"),
        })
    }
}

fn validate_manifest_invariants(manifest: &ReplayManifest) -> Result<(), BundleError> {
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(BundleError::InvalidManifest(format!(
            "unsupported schema_version {}",
            manifest.schema_version
        )));
    }
    if manifest.time_range.end_ms < manifest.time_range.start_ms {
        return Err(BundleError::InvalidManifest(
            "time_range.end_ms < time_range.start_ms".to_owned(),
        ));
    }
    if manifest.time_range.duration_ms
        != manifest.time_range.end_ms.saturating_sub(manifest.time_range.start_ms)
    {
        return Err(BundleError::InvalidManifest(
            "time_range.duration_ms does not equal end_ms - start_ms".to_owned(),
        ));
    }
    for sess in &manifest.sessions {
        if sess.ended_at_ms < sess.started_at_ms {
            return Err(BundleError::InvalidManifest(format!(
                "session `{}` has ended_at_ms < started_at_ms",
                sess.session_id
            )));
        }
        if sess.frame_chunks.is_empty() {
            return Err(BundleError::InvalidManifest(format!(
                "session `{}` has zero frame_chunks",
                sess.session_id
            )));
        }
    }
    Ok(())
}

fn validate_directory_bundle(dir: &Path) -> Result<BundleValidationReport, BundleError> {
    let manifest_path = dir.join("replay-manifest.json");
    let manifest_bytes = fs::read(&manifest_path).map_err(|source| BundleError::Io {
        path: manifest_path,
        source,
    })?;
    let manifest_sha256 = hex::encode(Sha256::digest(&manifest_bytes));
    let manifest: ReplayManifest = serde_json::from_slice(&manifest_bytes)?;
    validate_manifest_invariants(&manifest)?;

    let mut frame_chunk_count = 0usize;
    let mut throughput_series_count = 0usize;
    let mut total_keyframes = 0u64;
    let mut total_deltas = 0u64;

    for sess in &manifest.sessions {
        let tp_path = dir.join(&sess.throughput_series.chunk_ref);
        let tp_bytes = fs::read(&tp_path).map_err(|source| BundleError::Io {
            path: tp_path,
            source,
        })?;
        ThroughputSeries::decode(&tp_bytes).map_err(|e| BundleError::InvalidChunk {
            chunk: sess.throughput_series.chunk_ref.clone(),
            detail: e.to_string(),
        })?;
        throughput_series_count += 1;

        for chunk_ref in &sess.frame_chunks {
            let chunk_path = dir.join(&chunk_ref.path);
            let bytes = fs::read(&chunk_path).map_err(|source| BundleError::Io {
                path: chunk_path,
                source,
            })?;
            let actual_sha = hex::encode(Sha256::digest(&bytes));
            if actual_sha != chunk_ref.sha256 {
                return Err(BundleError::ChecksumMismatch {
                    asset: chunk_ref.path.clone(),
                    expected: chunk_ref.sha256.clone(),
                    actual: actual_sha,
                });
            }
            let ahcf = AhcfChunk::from_compressed(&bytes, manifest.container.compression).map_err(
                |e| BundleError::InvalidChunk {
                    chunk: chunk_ref.path.clone(),
                    detail: e.to_string(),
                },
            )?;
            let (kf, dl) = ahcf.verify_all_frames().map_err(|e| BundleError::InvalidChunk {
                chunk: chunk_ref.path.clone(),
                detail: e.to_string(),
            })?;
            if kf != chunk_ref.keyframe_count {
                return Err(BundleError::InvalidChunk {
                    chunk: chunk_ref.path.clone(),
                    detail: format!(
                        "manifest keyframe_count={} != actual={kf}",
                        chunk_ref.keyframe_count
                    ),
                });
            }
            frame_chunk_count += 1;
            total_keyframes += u64::from(kf);
            total_deltas += u64::from(dl);
        }
    }

    Ok(BundleValidationReport {
        mode: ContainerMode::Directory,
        session_count: manifest.sessions.len(),
        frame_chunk_count,
        throughput_series_count,
        total_keyframes,
        total_deltas,
        manifest_sha256,
    })
}

fn validate_ahrc_bundle(path: &Path) -> Result<BundleValidationReport, BundleError> {
    let reader = AhrcReader::open_file(path)?;
    let manifest = reader.manifest();
    validate_manifest_invariants(manifest)?;

    // Verify 4 KiB alignment of all TOC entries and manifest.
    if reader.toc().manifest_offset % AHCR_CHUNK_ALIGN != 0 {
        return Err(BundleError::InvalidHeader(format!(
            "manifest_offset {} is not 4 KiB aligned",
            reader.toc().manifest_offset
        )));
    }
    for (name, entry) in &reader.toc().entries {
        if entry.offset % AHCR_CHUNK_ALIGN != 0 {
            return Err(BundleError::InvalidHeader(format!(
                "entry `{name}` offset {} is not 4 KiB aligned",
                entry.offset
            )));
        }
    }

    let mut frame_chunk_count = 0usize;
    let mut throughput_series_count = 0usize;
    let mut total_keyframes = 0u64;
    let mut total_deltas = 0u64;

    for sess in &manifest.sessions {
        let _tp = reader.read_throughput_series(&sess.throughput_series.chunk_ref)?;
        throughput_series_count += 1;

        for chunk_ref in &sess.frame_chunks {
            let entry = reader
                .toc()
                .entries
                .get(&chunk_ref.path)
                .ok_or_else(|| BundleError::MissingAsset(chunk_ref.path.clone()))?;
            if entry.offset != chunk_ref.container_offset
                || entry.length != chunk_ref.container_length
            {
                return Err(BundleError::InvalidManifest(format!(
                    "chunk `{}` container offset/length disagrees with TOC",
                    chunk_ref.path
                )));
            }
            if entry.sha256 != chunk_ref.sha256 {
                return Err(BundleError::ChecksumMismatch {
                    asset: chunk_ref.path.clone(),
                    expected: chunk_ref.sha256.clone(),
                    actual: entry.sha256.clone(),
                });
            }
            let ahcf = reader.read_frame_chunk(&chunk_ref.path)?;
            let (kf, dl) = ahcf.verify_all_frames().map_err(|e| BundleError::InvalidChunk {
                chunk: chunk_ref.path.clone(),
                detail: e.to_string(),
            })?;
            if kf != chunk_ref.keyframe_count {
                return Err(BundleError::InvalidChunk {
                    chunk: chunk_ref.path.clone(),
                    detail: format!(
                        "manifest keyframe_count={} != actual={kf}",
                        chunk_ref.keyframe_count
                    ),
                });
            }
            frame_chunk_count += 1;
            total_keyframes += u64::from(kf);
            total_deltas += u64::from(dl);
        }
    }

    Ok(BundleValidationReport {
        mode: ContainerMode::SingleFile,
        session_count: manifest.sessions.len(),
        frame_chunk_count,
        throughput_series_count,
        total_keyframes,
        total_deltas,
        manifest_sha256: reader.toc().manifest_sha256.clone(),
    })
}

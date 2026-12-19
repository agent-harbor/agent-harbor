// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Headless `vt100` emulation emitting seekable `AHCF` v1 binary chunks,
//! Medium-LOD syntax rasters, and 250 ms Far-LOD PTY byte-throughput series.
//!
//! Normative specification: `specs/Infinite-Canvas-Session-Replay.md` §2
//! (`ICSR-AREQ2`) and §4.4.

use std::collections::BTreeMap;
use std::io;

use sha2::{Digest, Sha256};

use crate::ahcf::{AhcfChunkBuilder, ScreenGrid, compress_bytes, compute_sparse_delta};
use crate::clock_skew::apply_skew_ms;
use crate::curation::Redactor;
use crate::ingest::{IngestedSession, RawPtyEvent};
use crate::manifest::{
    CompressionKind, DEFAULT_THROUGHPUT_BUCKET_MS, FrameChunkRef, ThroughputSeries,
};

/// Tuning knobs for headless VT100 indexing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VtIndexConfig {
    /// Emit a full keyframe whenever this many replay milliseconds elapse since
    /// the last keyframe (default: 2000 ms).
    pub keyframe_interval_ms: u64,
    /// Emit a full keyframe whenever this many raw PTY bytes arrive since the
    /// last keyframe (default: 65536 bytes).
    pub keyframe_interval_bytes: u64,
    /// Minimum coalescing quantum for sparse delta frames (default: 16 ms = 60 Hz).
    /// Set to `0` or `1` for millisecond-exact frame emission.
    pub frame_quantum_ms: u64,
    /// Target duration of each binary `AHCF` chunk (default: 30000 ms).
    pub chunk_duration_ms: u64,
    /// Compression codec for emitted `AHCF` chunks (default: Zstd).
    pub compression: CompressionKind,
    /// Whether to pre-compute and embed Medium-LOD syntax rasters in keyframes.
    pub include_med_lod_raster: bool,
    /// Bucket duration for Far-LOD PTY byte-throughput series (default: 250 ms).
    pub throughput_bucket_ms: u16,
}

impl Default for VtIndexConfig {
    fn default() -> Self {
        Self {
            keyframe_interval_ms: 2_000,
            keyframe_interval_bytes: 65_536,
            frame_quantum_ms: 16,
            chunk_duration_ms: 30_000,
            compression: CompressionKind::Zstd,
            include_med_lod_raster: true,
            throughput_bucket_ms: DEFAULT_THROUGHPUT_BUCKET_MS,
        }
    }
}

/// One compressed `AHCF` chunk produced by indexing a session.
#[derive(Debug, Clone)]
pub struct EncodedFrameChunk {
    pub meta: FrameChunkRef,
    pub compressed_bytes: Vec<u8>,
}

/// Complete indexed output for a single session.
#[derive(Debug, Clone)]
pub struct IndexedSessionData {
    pub frame_chunks: Vec<EncodedFrameChunk>,
    pub throughput_series: ThroughputSeries,
    pub redaction_counts: BTreeMap<String, u64>,
}

/// Normalized PTY event with synchronized Unix epoch millisecond timestamp.
#[derive(Debug, Clone)]
struct NormalizedPtyEvent<'a> {
    ts_ms: u64,
    kind: NormalizedPtyKind<'a>,
}

#[derive(Debug, Clone)]
enum NormalizedPtyKind<'a> {
    Data(&'a [u8]),
    Resize { cols: u16, rows: u16 },
}

/// Index a single ingested session through a headless `vt100::Parser`, applying
/// `clock_skew_ms` normalization and optional deterministic [`Redactor`].
pub fn index_session(
    session: &IngestedSession,
    clock_skew_ms: i64,
    config: VtIndexConfig,
    redactor: &Redactor,
) -> io::Result<IndexedSessionData> {
    let started_at_ms = apply_skew_ms(session.raw_started_at_ms, clock_skew_ms);
    let ended_at_ms = apply_skew_ms(session.raw_ended_at_ms, clock_skew_ms).max(started_at_ms);

    let bucket_ms = config.throughput_bucket_ms.max(1);
    let initial_buckets =
        ((ended_at_ms.saturating_sub(started_at_ms)) / u64::from(bucket_ms) + 1) as usize;
    let mut throughput = ThroughputSeries::new(started_at_ms, bucket_ms, initial_buckets);

    let mut normalized: Vec<NormalizedPtyEvent<'_>> = Vec::with_capacity(session.pty_events.len());
    for ev in &session.pty_events {
        let raw_ms = ev.raw_ts_ns() / 1_000_000;
        let ts_ms = apply_skew_ms(raw_ms, clock_skew_ms);
        match ev {
            RawPtyEvent::Data { data, .. } => {
                throughput.record(ts_ms, data.len());
                normalized.push(NormalizedPtyEvent {
                    ts_ms,
                    kind: NormalizedPtyKind::Data(data.as_slice()),
                });
            }
            RawPtyEvent::Resize { cols, rows, .. } => {
                if *cols > 0 && *rows > 0 {
                    normalized.push(NormalizedPtyEvent {
                        ts_ms,
                        kind: NormalizedPtyKind::Resize {
                            cols: *cols,
                            rows: *rows,
                        },
                    });
                }
            }
        }
    }

    let mut parser =
        vt100::Parser::new(session.initial_rows.max(1), session.initial_cols.max(1), 0);
    let mut redaction_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut chunks: Vec<EncodedFrameChunk> = Vec::new();

    // Handle sessions with zero PTY events by emitting one blank keyframe.
    if normalized.is_empty() {
        let mut builder = AhcfChunkBuilder::new(started_at_ms, config.include_med_lod_raster);
        let grid = {
            let (pool, map) = builder.grapheme_pool_mut();
            ScreenGrid::from_vt100_screen_with_pool(parser.screen(), pool, map)
        };
        builder.push_keyframe(started_at_ms, &grid)?;
        chunks.push(finalize_chunk(
            &session.session_id,
            0,
            started_at_ms,
            ended_at_ms,
            builder,
            config.compression,
        )?);
        return Ok(IndexedSessionData {
            frame_chunks: chunks,
            throughput_series: throughput,
            redaction_counts,
        });
    }

    let chunk_duration_ms = config.chunk_duration_ms.max(1_000);
    let quantum_ms = config.frame_quantum_ms;

    // Emit initial baseline state if the first PTY event is strictly after started_at_ms.
    let first_ts_ms = normalized[0].ts_ms.min(started_at_ms);
    let mut chunk_idx: usize = 0;
    let mut chunk_start_ms = first_ts_ms;
    let mut chunk_end_ms = first_ts_ms;
    let mut builder = AhcfChunkBuilder::new(chunk_start_ms, config.include_med_lod_raster);

    let mut prev_grid: Option<ScreenGrid> = None;
    let mut last_kf_ts_ms: u64 = first_ts_ms;
    let mut bytes_since_kf: u64 = 0;

    if started_at_ms < normalized[0].ts_ms {
        let grid = snapshot_and_redact(&parser, &mut builder, redactor, &mut redaction_counts);
        builder.push_keyframe(started_at_ms, &grid)?;
        prev_grid = Some(grid);
        last_kf_ts_ms = started_at_ms;
    }

    let mut i = 0usize;
    while i < normalized.len() {
        let group_start_ts = normalized[i].ts_ms;
        let mut group_end_ts;
        let mut saw_resize = false;
        let mut group_bytes: u64 = 0;

        // Always consume every event at the exact same ms timestamp, and when
        // `quantum_ms > 1`, coalesce subsequent Data events within the quantum
        // window (stopping before a Resize or chunk boundary).
        loop {
            match normalized[i].kind {
                NormalizedPtyKind::Data(bytes) => {
                    parser.process(bytes);
                    group_bytes = group_bytes.saturating_add(bytes.len() as u64);
                }
                NormalizedPtyKind::Resize { cols, rows } => {
                    parser.screen_mut().set_size(rows, cols);
                    saw_resize = true;
                }
            }
            group_end_ts = normalized[i].ts_ms;
            i += 1;

            if i >= normalized.len() {
                break;
            }
            let next = &normalized[i];
            let same_ms = next.ts_ms == group_end_ts;
            if same_ms {
                continue;
            }
            if quantum_ms <= 1 || saw_resize {
                break;
            }
            if matches!(next.kind, NormalizedPtyKind::Resize { .. }) {
                break;
            }
            if next.ts_ms.saturating_sub(group_start_ts) >= quantum_ms {
                break;
            }
            if next.ts_ms.saturating_sub(chunk_start_ms) >= chunk_duration_ms {
                break;
            }
        }

        bytes_since_kf = bytes_since_kf.saturating_add(group_bytes);

        // Rotate to a new self-contained AHCF chunk if chunk_duration_ms elapsed.
        if builder.keyframe_count() > 0
            && group_end_ts.saturating_sub(chunk_start_ms) >= chunk_duration_ms
        {
            chunks.push(finalize_chunk(
                &session.session_id,
                chunk_idx,
                chunk_start_ms,
                chunk_end_ms,
                builder,
                config.compression,
            )?);
            chunk_idx += 1;
            chunk_start_ms = group_end_ts;
            chunk_end_ms = group_end_ts;
            builder = AhcfChunkBuilder::new(chunk_start_ms, config.include_med_lod_raster);
            prev_grid = None;
        }

        let curr_grid = snapshot_and_redact(&parser, &mut builder, redactor, &mut redaction_counts);
        chunk_end_ms = chunk_end_ms.max(group_end_ts);

        let need_keyframe = match &prev_grid {
            None => true,
            Some(prev) => {
                saw_resize
                    || prev.cols != curr_grid.cols
                    || prev.rows != curr_grid.rows
                    || prev.mode_flags != curr_grid.mode_flags
                    || group_end_ts.saturating_sub(last_kf_ts_ms) >= config.keyframe_interval_ms
                    || bytes_since_kf >= config.keyframe_interval_bytes
            }
        };

        if need_keyframe {
            builder.push_keyframe(group_end_ts, &curr_grid)?;
            last_kf_ts_ms = group_end_ts;
            bytes_since_kf = 0;
            prev_grid = Some(curr_grid);
        } else if let Some(prev) = &prev_grid {
            // Skip completely identical frames to keep delta streams tight.
            if prev.cells != curr_grid.cells
                || prev.cursor_col != curr_grid.cursor_col
                || prev.cursor_row != curr_grid.cursor_row
                || prev.cursor_flags != curr_grid.cursor_flags
            {
                let rel_ts_ms =
                    group_end_ts.saturating_sub(chunk_start_ms).min(u64::from(u32::MAX)) as u32;
                let delta = compute_sparse_delta(prev, &curr_grid, rel_ts_ms);
                builder.push_delta(&delta)?;
                prev_grid = Some(curr_grid);
            }
        }
    }

    if builder.keyframe_count() > 0 {
        chunks.push(finalize_chunk(
            &session.session_id,
            chunk_idx,
            chunk_start_ms,
            chunk_end_ms.max(ended_at_ms.min(chunk_start_ms.saturating_add(chunk_duration_ms))),
            builder,
            config.compression,
        )?);
    }

    Ok(IndexedSessionData {
        frame_chunks: chunks,
        throughput_series: throughput,
        redaction_counts,
    })
}

fn snapshot_and_redact(
    parser: &vt100::Parser,
    builder: &mut AhcfChunkBuilder,
    redactor: &Redactor,
    counts: &mut BTreeMap<String, u64>,
) -> ScreenGrid {
    let (pool, map) = builder.grapheme_pool_mut();
    let mut grid = ScreenGrid::from_vt100_screen_with_pool(parser.screen(), pool, map);
    if redactor.is_enabled() {
        // Borrow immutable slice of pool to resolve any multi-codepoint graphemes during scan.
        let pool_snapshot: &[String] = pool.as_slice();
        redactor.redact_grid(&mut grid, Some(pool_snapshot), counts);
    }
    grid
}

fn finalize_chunk(
    session_id: &str,
    chunk_idx: usize,
    start_ms: u64,
    end_ms: u64,
    builder: AhcfChunkBuilder,
    compression: CompressionKind,
) -> io::Result<EncodedFrameChunk> {
    let keyframe_count = builder.keyframe_count();
    let uncompressed = builder.finish()?;
    let compressed_bytes = compress_bytes(&uncompressed, compression)?;
    let sha256 = hex::encode(Sha256::digest(&compressed_bytes));

    let chunk_id = format!("{session_id}_{chunk_idx:04}");
    let path = format!("chunks/frames/{chunk_id}.ahcf");
    let container_length = compressed_bytes.len() as u64;

    Ok(EncodedFrameChunk {
        meta: FrameChunkRef {
            chunk_id,
            path,
            container_offset: 0,
            container_length,
            start_ms,
            end_ms: end_ms.max(start_ms),
            keyframe_count,
            sha256,
        },
        compressed_bytes,
    })
}

/// Reference byte-0 `vt100::Parser` replay up to `target_ms` (inclusive) for
/// verification tests proving bit-exact equivalence with `AHCF` seek.
pub fn reference_vt100_replay_at(
    session: &IngestedSession,
    clock_skew_ms: i64,
    target_ms: u64,
) -> ScreenGrid {
    let mut parser =
        vt100::Parser::new(session.initial_rows.max(1), session.initial_cols.max(1), 0);
    for ev in &session.pty_events {
        let ts_ms = apply_skew_ms(ev.raw_ts_ns() / 1_000_000, clock_skew_ms);
        if ts_ms > target_ms {
            break;
        }
        match ev {
            RawPtyEvent::Data { data, .. } => parser.process(data),
            RawPtyEvent::Resize { cols, rows, .. } if *cols > 0 && *rows > 0 => {
                parser.screen_mut().set_size(*rows, *cols);
            }
            _ => {}
        }
    }
    ScreenGrid::from_vt100_screen(parser.screen())
}

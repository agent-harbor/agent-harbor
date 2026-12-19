/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Deterministic synthetic multi-session replay fixture generator producing
 * spec-compliant `replay-manifest.json` v1, `AHCF` v1 binary chunks (with
 * keyframes, sparse row deltas, scroll-ups, TrueColor ANSI, SGR attributes,
 * UTF-8 grapheme pool entries, and Medium-LOD syntax rasters), Far-LOD
 * throughput series, and single-file `.ahrc` (`AHCR` v1) containers.
 *
 * Uses a seeded Mulberry32 PRNG — zero `Math.random()` — so fixtures are
 * 100% reproducible across runs and platforms.
 */

import {
  AHCF_GRAPHEME_POOL_BIT,
  CELL_ATTR_BOLD,
  CELL_ATTR_DIM,
  CELL_ATTR_ITALIC,
  CELL_ATTR_UNDERLINE,
  encodeAhcfChunk,
  packRgba,
  type AhcfDeltaInput,
  type AhcfKeyframeInput,
} from '../codec/ahcf';
import { encodeAhcrContainer } from '../codec/ahcr';
import type {
  FrameChunkDescriptor,
  HostEntry,
  MilestoneEntry,
  ReplayManifest,
  SessionEntry,
  SessionRole,
} from '../codec/manifest';
import { encodeThroughputSeries } from '../codec/throughput';

export interface SyntheticFixtureOptions {
  /** Deterministic PRNG seed (default: 42). */
  seed?: number;
  /** Number of sessions to synthesize (default: 12). */
  sessionCount?: number;
  /** Base epoch timestamp in ms (default: 1797300000000). */
  baseStartMs?: number;
  /** Total replay duration in ms (default: 60000). */
  durationMs?: number;
  /** Terminal columns per session (default: 80). */
  cols?: number;
  /** Terminal rows per session (default: 24). */
  rows?: number;
  /** Number of AHCF chunks per session (default: 2). */
  chunksPerSession?: number;
  /** Include pre-computed Medium-LOD rasters in AHCF chunks (default: true). */
  includeMedLodRaster?: boolean;
  /** Also build a packed single-file `.ahrc` container buffer (default: true). */
  buildAhrc?: boolean;
}

export interface SyntheticReplayFixture {
  /** Directory-mode manifest. */
  manifest: ReplayManifest;
  /** Unpacked directory files keyed by relative path (`chunks/...`). */
  files: Map<string, Uint8Array>;
  /** Packed single-file `.ahrc` (`AHCR` v1) container bytes (if `buildAhrc !== false`). */
  ahrcBytes: Uint8Array | null;
  /** Container-mode manifest with populated `container_offset` & `container_length`. */
  ahrcManifest: ReplayManifest | null;
}

function createMulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function writeTextRow(
  codepoints: Uint32Array,
  fgRgba: Uint32Array,
  bgRgba: Uint32Array,
  attrs: Uint8Array,
  cols: number,
  row: number,
  text: string,
  fg: number,
  bg = 0,
  attr = 0,
  graphemePool?: Map<string, number>,
): void {
  const rowBase = row * cols;
  let col = 0;
  for (const ch of text) {
    if (col >= cols) break;
    const cp = ch.codePointAt(0) ?? 0x20;
    if (cp > 0xffff && graphemePool) {
      let poolIdx = graphemePool.get(ch);
      if (poolIdx === undefined) {
        poolIdx = graphemePool.size;
        graphemePool.set(ch, poolIdx);
      }
      codepoints[rowBase + col] = (AHCF_GRAPHEME_POOL_BIT | poolIdx) >>> 0;
    } else {
      codepoints[rowBase + col] = cp;
    }
    fgRgba[rowBase + col] = fg;
    bgRgba[rowBase + col] = bg;
    attrs[rowBase + col] = attr;
    col++;
  }
}

function makeLineSpan(
  cols: number,
  text: string,
  fg: number,
  bg = 0,
  attr = 0,
): {
  startCol: number;
  codepoints: Uint32Array;
  fgRgba: Uint32Array;
  bgRgba: Uint32Array;
  attrs: Uint8Array;
} {
  const trimmed = text.slice(0, cols);
  const len = trimmed.length;
  const codepoints = new Uint32Array(len);
  const fgRgba = new Uint32Array(len);
  const bgRgba = new Uint32Array(len);
  const attrs = new Uint8Array(len);
  let i = 0;
  for (const ch of trimmed) {
    if (i >= len) break;
    codepoints[i] = ch.codePointAt(0) ?? 0x20;
    fgRgba[i] = fg;
    bgRgba[i] = bg;
    attrs[i] = attr;
    i++;
  }
  return { startCol: 0, codepoints, fgRgba, bgRgba, attrs };
}

const SAMPLE_LINES = [
  '   Compiling ah-canvas-replay v0.1.0 (/workspace/crates/ah-canvas-replay)',
  '   Compiling ah-recorder v0.6.19 (/workspace/crates/ah-recorder)',
  '    Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.42s',
  '     Running tests/indexer_seek_equivalence.rs (48 passed; 0 failed)',
  '  [agent] Verifying planar RLE keyframe + sparse row delta stream...',
  '  [anti-halting] Progress heartbeat nominal (throughput 14.2 KB/s)',
  '  [git] Committed 7f3a91c: feat(canvas-replay): wire deterministic camera',
  '  [vitest] ✓ src/__tests__/camera.test.ts (14 tests) 18ms',
];

/**
 * Deterministically build a realistic multi-session synthetic replay bundle
 * (directory map + optional `.ahrc` single-file container).
 */
export async function createSyntheticReplayFixture(
  options: SyntheticFixtureOptions = {},
): Promise<SyntheticReplayFixture> {
  const seed = options.seed ?? 42;
  const sessionCount = Math.max(1, options.sessionCount ?? 12);
  const baseStartMs = options.baseStartMs ?? 1797300000000;
  const durationMs = Math.max(4000, options.durationMs ?? 60000);
  const cols = options.cols ?? 80;
  const rows = options.rows ?? 24;
  const chunksPerSession = Math.max(1, options.chunksPerSession ?? 2);
  const includeMedLodRaster = options.includeMedLodRaster ?? true;
  const buildAhrc = options.buildAhrc ?? true;

  const rand = createMulberry32(seed);

  const hosts: HostEntry[] = [
    { id: 'fleet-01', label: 'builder-eu-1', clock_skew_ms: 0 },
    { id: 'fleet-02', label: 'builder-eu-2', clock_skew_ms: -420 },
    { id: 'fleet-03', label: 'builder-us-1', clock_skew_ms: 310 },
  ];

  const milestones: MilestoneEntry[] = [
    {
      id: 'M0',
      title: 'VT Indexer & Binary Format',
      color: '#3B82F6',
      start_ms: baseStartMs,
      end_ms: baseStartMs + Math.floor(durationMs * 0.4),
    },
    {
      id: 'M1',
      title: 'Canvas Engine & Lifecycle',
      color: '#10B981',
      start_ms: baseStartMs + Math.floor(durationMs * 0.2),
      end_ms: baseStartMs + Math.floor(durationMs * 0.75),
    },
    {
      id: 'M2',
      title: 'Multi-LOD Renderer & Layouts',
      color: '#A855F7',
      start_ms: baseStartMs + Math.floor(durationMs * 0.45),
      end_ms: baseStartMs + durationMs,
    },
  ];

  const roles: SessionRole[] = ['manager', 'coord', 'impl', 'review', 'supervisor'];
  const agents = ['claude-code', 'codex', 'gemini-cli'];

  const colorGreen = packRgba(52, 211, 153, 255);
  const colorCyan = packRgba(56, 189, 248, 255);
  const colorAmber = packRgba(251, 191, 36, 255);
  const colorMuted = packRgba(148, 163, 184, 255);

  const files = new Map<string, Uint8Array>();
  const sessions: SessionEntry[] = [];

  for (let i = 0; i < sessionCount; i++) {
    const id = `sess-${String(i).padStart(3, '0')}`;
    const role: SessionRole =
      i === 0 ? 'manager' : i <= 2 ? 'coord' : roles[2 + (i % (roles.length - 2))]!;
    const parentId =
      i === 0 ? null : i <= 2 ? 'sess-000' : `sess-${String(1 + (i % 2)).padStart(3, '0')}`;
    const host = hosts[i % hosts.length]!;
    const milestone = milestones[i % milestones.length]!;
    const agent = agents[i % agents.length]!;

    // Staggered spawn across the first 45% of the campaign, running 35%–55% of total duration.
    const startOffset =
      i === 0
        ? 0
        : Math.floor(((i / Math.max(1, sessionCount)) * 0.45 + rand() * 0.05) * durationMs);
    const sessionLen = Math.max(2000, Math.floor((0.35 + rand() * 0.2) * durationMs));
    const startedAtMs = baseStartMs + startOffset;
    const endedAtMs = Math.min(baseStartMs + durationMs, startedAtMs + sessionLen);
    const actualLen = Math.max(1000, endedAtMs - startedAtMs);

    const bucketMs = 250;
    const bucketCount = Math.max(4, Math.ceil(actualLen / bucketMs));
    const throughputSamples = new Uint32Array(bucketCount);
    for (let b = 0; b < bucketCount; b++) {
      const wave = 0.5 + 0.5 * Math.sin((b + i * 3) * 0.35);
      throughputSamples[b] = Math.floor(256 + wave * 48000 + rand() * 4096);
    }
    const throughputPath = `chunks/throughput/${id}.bin`;
    files.set(throughputPath, encodeThroughputSeries(throughputSamples));

    // Encode `chunksPerSession` AHCF v1 chunks covering [startedAtMs, endedAtMs].
    const chunkSpan = Math.max(500, Math.ceil(actualLen / chunksPerSession));
    const frameChunks: FrameChunkDescriptor[] = [];

    for (let c = 0; c < chunksPerSession; c++) {
      const cStart = startedAtMs + c * chunkSpan;
      const cEnd = Math.min(endedAtMs, cStart + chunkSpan);
      if (cStart > endedAtMs) break;

      const chunkId = `${id}_${String(c).padStart(4, '0')}`;
      const chunkPath = `chunks/frames/${chunkId}.ahcf`;

      const graphemePool = new Map<string, number>();
      const cellCount = cols * rows;
      const codepoints = new Uint32Array(cellCount).fill(0x20);
      const fgRgba = new Uint32Array(cellCount);
      const bgRgba = new Uint32Array(cellCount);
      const attrs = new Uint8Array(cellCount);

      writeTextRow(
        codepoints,
        fgRgba,
        bgRgba,
        attrs,
        cols,
        0,
        `🚀 ${id} [${role}] @ ${host.label} (${milestone.id})`,
        colorCyan,
        0,
        CELL_ATTR_BOLD,
        graphemePool,
      );
      writeTextRow(
        codepoints,
        fgRgba,
        bgRgba,
        attrs,
        cols,
        1,
        `agent=${agent} chunk=${c} started=${cStart}`,
        colorMuted,
        0,
        CELL_ATTR_DIM,
        graphemePool,
      );
      for (let r = 2; r < Math.min(rows - 2, 10); r++) {
        const sample = SAMPLE_LINES[(i + c + r) % SAMPLE_LINES.length]!;
        writeTextRow(
          codepoints,
          fgRgba,
          bgRgba,
          attrs,
          cols,
          r,
          sample,
          r % 3 === 0 ? colorGreen : r % 3 === 1 ? colorAmber : 0,
          0,
          r === 3 ? CELL_ATTR_ITALIC : r === 4 ? CELL_ATTR_UNDERLINE : 0,
          graphemePool,
        );
      }

      const kf0: AhcfKeyframeInput = {
        relTsMs: 0,
        cols,
        rows,
        cursor: { col: 2, row: Math.min(rows - 1, 10), visible: true, style: 'block' },
        altScreen: false,
        codepoints,
        fgRgba,
        bgRgba,
        attrs,
      };

      const midRel = Math.max(100, Math.floor((cEnd - cStart) * 0.4));
      const delta1: AhcfDeltaInput = {
        relTsMs: midRel,
        cursor: { col: 18, row: Math.min(rows - 1, 11), visible: true, style: 'beam' },
        scrollUpLines: 1,
        dirtyRows: [
          {
            rowIdx: rows - 1,
            spans: [
              makeLineSpan(
                cols,
                `[${id}] streaming delta t=+${midRel}ms ok`,
                colorGreen,
                0,
                CELL_ATTR_BOLD,
              ),
            ],
          },
        ],
      };

      const lateRel = Math.max(midRel + 100, Math.floor((cEnd - cStart) * 0.8));
      const delta2: AhcfDeltaInput = {
        relTsMs: lateRel,
        cursor: { col: 0, row: rows - 1, visible: true, style: 'underline' },
        scrollUpLines: 0,
        dirtyRows: [
          {
            rowIdx: rows - 2,
            spans: [makeLineSpan(cols, `[${id}] checkpoint t=+${lateRel}ms`, colorCyan, 0, 0)],
          },
        ],
      };

      const chunkBytes = encodeAhcfChunk({
        baseTsMs: cStart,
        includeMedLodRaster,
        graphemePool: Array.from(graphemePool.keys()),
        frames: [
          { kind: 'keyframe', frame: kf0 },
          { kind: 'delta', frame: delta1 },
          { kind: 'delta', frame: delta2 },
        ],
      });

      files.set(chunkPath, chunkBytes);
      frameChunks.push({
        chunk_id: chunkId,
        path: chunkPath,
        start_ms: cStart,
        end_ms: cEnd,
        keyframe_count: 1,
        sha256: '',
      });
    }

    const events: SessionEntry['events'] = [];
    if (i % 4 === 1) {
      events.push({
        ts_ms: startedAtMs + Math.floor(actualLen * 0.45),
        kind: 'anti_halting_recovery',
        label: 'Deadlock detected -> auto-resumed worker',
        severity: 'warning',
        anchor_byte: 65536,
      });
    } else if (i % 4 === 2) {
      events.push({
        ts_ms: startedAtMs + Math.floor(actualLen * 0.35),
        kind: 'inbox_decision',
        label: 'Awaiting operator Inbox approval',
        severity: 'info',
        anchor_byte: 32768,
      });
    }
    events.push({
      ts_ms: startedAtMs + Math.floor(actualLen * 0.85),
      kind: 'test_pass',
      label: 'cargo test --workspace (passed)',
      severity: 'success',
      anchor_byte: 120000,
    });

    sessions.push({
      session_id: id,
      parent_session_id: parentId,
      host: host.id,
      agent,
      role,
      milestone: milestone.id,
      repo: 'github.com/agent-harbor/agent-harbor',
      started_at_ms: startedAtMs,
      ended_at_ms: endedAtMs,
      raw_started_at_ms: startedAtMs - host.clock_skew_ms,
      raw_ended_at_ms: endedAtMs - host.clock_skew_ms,
      initial_cols: cols,
      initial_rows: rows,
      exit_status: i % 9 === 8 ? 'error' : 'completed',
      source_ahr: {
        filename: `${id}.ahr`,
        sha256: `synthetic-${id}`,
        download_url: null,
      },
      commits: [
        {
          sha: `a1b2c3d4e5f6000000000000000000000000${String(i).padStart(4, '0')}`,
          short_sha: `a1b2${String(i).padStart(3, '0')}`,
          branch: `agents/${milestone.id.toLowerCase()}`,
          message_summary: `Implement ${milestone.title} step ${i}`,
          ts_ms: startedAtMs + Math.floor(actualLen * 0.8),
        },
      ],
      events,
      throughput_series: {
        bucket_ms: bucketMs,
        chunk_ref: throughputPath,
      },
      frame_chunks: frameChunks,
    });
  }

  const manifest: ReplayManifest = {
    schema_version: 1,
    bundle_id: `synthetic-fleet-${sessionCount}-s${seed}`,
    title: `Synthetic Fleet Replay (${sessionCount} sessions)`,
    created_at: '2026-12-15T23:00:00Z',
    time_range: {
      start_ms: baseStartMs,
      end_ms: baseStartMs + durationMs,
      duration_ms: durationMs,
    },
    container: {
      mode: 'directory',
      compression: 'none',
      chunk_duration_ms: Math.ceil(durationMs / chunksPerSession),
    },
    redaction: {
      applied: true,
      rules_sha256: '0000000000000000000000000000000000000000000000000000000000000000',
      counts: { api_keys: 0, hostnames: 0, home_paths: 0 },
    },
    hosts,
    milestones,
    dead_air_spans: [],
    bookmarks: [
      {
        id: 'bm-start',
        ts_ms: baseStartMs + Math.floor(durationMs * 0.1),
        session_id: 'sess-000',
        title: 'Fleet bootstrap surge',
        category: 'milestone',
      },
    ],
    sessions,
  };

  let ahrcBytes: Uint8Array | null = null;
  let ahrcManifest: ReplayManifest | null = null;
  if (buildAhrc) {
    const packed = await encodeAhcrContainer(manifest, files, {
      compressToc: false,
      compression: 'none',
    });
    ahrcBytes = packed.bytes;
    ahrcManifest = packed.manifest;
  }

  return {
    manifest,
    files,
    ahrcBytes,
    ahrcManifest,
  };
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Far-LOD PTY byte-throughput series binary codec & O(1) sampler
 * (`specs/Infinite-Canvas-Session-Replay.md` §4.3, §4.6, §5.4).
 *
 * Wire format: contiguous little-endian `u32` samples of `bytes_per_sec` per
 * `bucket_ms` (default 250 ms) starting at `session.started_at_ms`.
 */

export interface ThroughputSample {
  bytesPerSec: number;
  /** Normalized Far-LOD heat in [0, 1] via `min(1, log2(1 + bytesPerSec) / 18)`. */
  normalizedHeat: number;
}

export const AHTP_MAGIC = [0x41, 0x48, 0x54, 0x50] as const; // "AHTP"
export const AHTP_VERSION = 1;
export const AHTP_HEADER_SIZE = 20;

export function decodeThroughputSeries(bytes: Uint8Array): Uint32Array {
  // Support Rust M0 `AHTP` v1 framed throughput series:
  //   0..4:   magic = "AHTP"
  //   4..6:   version: u16 = 1
  //   6..8:   bucket_ms: u16 (> 0)
  //   8..16:  start_ms: u64
  //   16..20: count: u32
  //   20..:   count * u32 raw PTY bytes per bucket (converted to bytes/sec)
  if (
    bytes.byteLength >= AHTP_HEADER_SIZE &&
    bytes[0] === AHTP_MAGIC[0] &&
    bytes[1] === AHTP_MAGIC[1] &&
    bytes[2] === AHTP_MAGIC[2] &&
    bytes[3] === AHTP_MAGIC[3]
  ) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const version = view.getUint16(4, true);
    if (version !== AHTP_VERSION) {
      throw new Error(`Unsupported AHTP throughput version ${version}; expected ${AHTP_VERSION}`);
    }
    const bucketMs = view.getUint16(6, true);
    if (bucketMs === 0) {
      throw new Error('Invalid AHTP header: bucket_ms must be non-zero');
    }
    const count = view.getUint32(16, true);
    const expectedLen = AHTP_HEADER_SIZE + count * 4;
    if (bytes.byteLength < expectedLen) {
      throw new Error(
        `Truncated AHTP throughput payload: expected ${expectedLen} bytes, got ${bytes.byteLength}`,
      );
    }
    const out = new Uint32Array(count);
    const scale = 1000 / bucketMs;
    for (let i = 0; i < count; i++) {
      const bucketBytes = view.getUint32(AHTP_HEADER_SIZE + i * 4, true);
      out[i] = Math.min(0xffffffff, Math.round(bucketBytes * scale)) >>> 0;
    }
    return out;
  }

  if (bytes.byteLength % 4 !== 0) {
    throw new Error(
      `Invalid throughput series length ${bytes.byteLength}: expected multiple of 4 bytes`,
    );
  }
  const count = bytes.byteLength / 4;
  const out = new Uint32Array(count);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let i = 0; i < count; i++) {
    out[i] = view.getUint32(i * 4, true);
  }
  return out;
}

export function encodeThroughputSeries(samples: Uint32Array | readonly number[]): Uint8Array {
  const out = new Uint8Array(samples.length * 4);
  const view = new DataView(out.buffer);
  for (let i = 0; i < samples.length; i++) {
    view.setUint32(i * 4, (samples[i] ?? 0) >>> 0, true);
  }
  return out;
}

/**
 * O(1) Far-LOD throughput lookup matching §5.4 (`log2(1 + bytes_per_sec) / 18`).
 */
export function sampleThroughputSeries(
  samples: Uint32Array | undefined,
  bucketMs: number,
  sessionStartMs: number,
  targetTsMs: number,
): ThroughputSample {
  if (!samples || samples.length === 0 || bucketMs <= 0 || targetTsMs < sessionStartMs) {
    return { bytesPerSec: 0, normalizedHeat: 0 };
  }
  const idx = Math.floor((targetTsMs - sessionStartMs) / bucketMs);
  if (idx < 0 || idx >= samples.length) {
    return { bytesPerSec: 0, normalizedHeat: 0 };
  }
  const bytesPerSec = samples[idx]!;
  const normalizedHeat = Math.min(1, Math.log2(1 + bytesPerSec) / 18);
  return { bytesPerSec, normalizedHeat };
}

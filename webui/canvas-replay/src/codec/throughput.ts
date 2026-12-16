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

export function decodeThroughputSeries(bytes: Uint8Array): Uint32Array {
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

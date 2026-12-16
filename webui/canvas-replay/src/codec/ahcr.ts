/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Single-file `.ahrc` portable container (`AHCR` v1) binary header, trailer TOC
 * decoder, and encoder matching `specs/Infinite-Canvas-Session-Replay.md` §4.5.
 *
 * Layout (little-endian):
 *   Header (24 bytes):
 *     0..4:   magic = b"AHCR" (0x41, 0x48, 0x43, 0x52)
 *     4..6:   version: u16 = 1
 *     6..8:   flags: u16 (bit 0 = toc_gzip_compressed)
 *     8..16:  toc_offset: u64
 *     16..24: toc_length: u64
 *   Contiguous compressed chunk blobs aligned to 4 KiB (4096-byte) boundaries
 *   Trailer TOC (JSON, gzip-compressed or raw UTF-8)
 */

import type { CompressionKind, ReplayManifest } from './manifest';

export const AHCR_MAGIC = [0x41, 0x48, 0x43, 0x52] as const; // "AHCR"
export const AHCR_VERSION = 1;
export const AHCR_HEADER_SIZE = 24;
export const AHCR_BLOB_ALIGNMENT = 4096;
export const AHCR_FLAG_TOC_GZIP = 0x0001;

export interface AhcrHeader {
  version: number;
  flags: number;
  tocOffset: number;
  tocLength: number;
}

export interface AhcrTocEntry {
  offset: number;
  length: number;
  compression?: CompressionKind;
  sha256?: string;
}

export interface AhcrToc {
  manifest_offset: number;
  manifest_length: number;
  entries: Record<string, AhcrTocEntry>;
}

export class AhcrDecodeError extends Error {
  constructor(message: string) {
    super(`AHCR decode error: ${message}`);
    this.name = 'AhcrDecodeError';
  }
}

function readSafeU64(view: DataView, byteOffset: number, fieldName: string): number {
  const big = view.getBigUint64(byteOffset, true);
  if (big > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new AhcrDecodeError(`${fieldName} exceeds Number.MAX_SAFE_INTEGER (${big.toString()})`);
  }
  return Number(big);
}

/**
 * Parse the 24-byte `AHCR` v1 container header.
 */
export function parseAhcrHeader(bytes: Uint8Array): AhcrHeader {
  if (bytes.byteLength < AHCR_HEADER_SIZE) {
    throw new AhcrDecodeError(
      `header truncated: expected at least ${AHCR_HEADER_SIZE} bytes, got ${bytes.byteLength}`,
    );
  }
  if (
    bytes[0] !== AHCR_MAGIC[0] ||
    bytes[1] !== AHCR_MAGIC[1] ||
    bytes[2] !== AHCR_MAGIC[2] ||
    bytes[3] !== AHCR_MAGIC[3]
  ) {
    const got = Array.from(bytes.subarray(0, 4))
      .map(b => b.toString(16).padStart(2, '0'))
      .join(' ');
    throw new AhcrDecodeError(`invalid magic bytes: expected 'AHCR', got [${got}]`);
  }

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = view.getUint16(4, true);
  if (version !== AHCR_VERSION) {
    throw new AhcrDecodeError(`unsupported AHCR version ${version}; expected ${AHCR_VERSION}`);
  }
  const flags = view.getUint16(6, true);
  const tocOffset = readSafeU64(view, 8, 'toc_offset');
  const tocLength = readSafeU64(view, 16, 'toc_length');

  if (tocOffset < AHCR_HEADER_SIZE) {
    throw new AhcrDecodeError(`invalid toc_offset ${tocOffset}; must be >= ${AHCR_HEADER_SIZE}`);
  }
  if (tocLength === 0) {
    throw new AhcrDecodeError('invalid toc_length 0');
  }

  return { version, flags, tocOffset, tocLength };
}

async function gunzipBytes(bytes: Uint8Array): Promise<Uint8Array> {
  if (typeof DecompressionStream === 'undefined') {
    throw new AhcrDecodeError('DecompressionStream is unavailable for gzip TOC decoding');
  }
  const stream = new Blob([bytes as Uint8Array<ArrayBuffer>])
    .stream()
    .pipeThrough(new DecompressionStream('gzip'));
  const ab = await new Response(stream).arrayBuffer();
  return new Uint8Array(ab);
}

async function gzipBytes(bytes: Uint8Array): Promise<Uint8Array> {
  if (typeof CompressionStream === 'undefined') {
    throw new AhcrDecodeError('CompressionStream is unavailable for gzip TOC encoding');
  }
  const stream = new Blob([bytes as Uint8Array<ArrayBuffer>])
    .stream()
    .pipeThrough(new CompressionStream('gzip'));
  const ab = await new Response(stream).arrayBuffer();
  return new Uint8Array(ab);
}

/**
 * Decode the trailer TOC JSON payload (supports both raw UTF-8 JSON and gzip-compressed JSON).
 */
export async function parseAhcrToc(bytes: Uint8Array, flags = 0): Promise<AhcrToc> {
  const isGzipMagic = bytes.byteLength >= 2 && bytes[0] === 0x1f && bytes[1] === 0x8b;
  const payload =
    (flags & AHCR_FLAG_TOC_GZIP) !== 0 || isGzipMagic ? await gunzipBytes(bytes) : bytes;

  const text = new TextDecoder('utf-8', { fatal: true }).decode(payload);
  let parsed: unknown;
  try {
    parsed = JSON.parse(text) as unknown;
  } catch (err) {
    throw new AhcrDecodeError(
      `TOC JSON parse failed: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new AhcrDecodeError('TOC root must be a JSON object');
  }
  const obj = parsed as Record<string, unknown>;
  const manifest_offset = obj['manifest_offset'];
  const manifest_length = obj['manifest_length'];
  if (
    typeof manifest_offset !== 'number' ||
    !Number.isInteger(manifest_offset) ||
    manifest_offset < AHCR_HEADER_SIZE
  ) {
    throw new AhcrDecodeError('TOC missing valid integer manifest_offset');
  }
  if (
    typeof manifest_length !== 'number' ||
    !Number.isInteger(manifest_length) ||
    manifest_length <= 0
  ) {
    throw new AhcrDecodeError('TOC missing valid positive integer manifest_length');
  }

  const rawEntries = obj['entries'];
  const entries: Record<string, AhcrTocEntry> = {};

  if (Array.isArray(rawEntries)) {
    for (const item of rawEntries) {
      if (typeof item !== 'object' || item === null) {
        throw new AhcrDecodeError('TOC entry must be an object');
      }
      const rec = item as Record<string, unknown>;
      const key =
        typeof rec['path'] === 'string'
          ? rec['path']
          : typeof rec['chunk_id'] === 'string'
            ? rec['chunk_id']
            : typeof rec['id'] === 'string'
              ? rec['id']
              : null;
      if (!key) {
        throw new AhcrDecodeError('TOC array entry missing path/chunk_id');
      }
      entries[key] = parseTocEntry(rec, key);
    }
  } else if (typeof rawEntries === 'object' && rawEntries !== null) {
    for (const [key, value] of Object.entries(rawEntries as Record<string, unknown>)) {
      if (typeof value !== 'object' || value === null) {
        throw new AhcrDecodeError(`TOC entry '${key}' must be an object`);
      }
      entries[key] = parseTocEntry(value as Record<string, unknown>, key);
    }
  } else if (rawEntries !== undefined) {
    throw new AhcrDecodeError('TOC entries must be an object map or array');
  }

  return { manifest_offset, manifest_length, entries };
}

function parseTocEntry(rec: Record<string, unknown>, key: string): AhcrTocEntry {
  const offset = rec['offset'];
  const length = rec['length'];
  if (typeof offset !== 'number' || !Number.isInteger(offset) || offset < AHCR_HEADER_SIZE) {
    throw new AhcrDecodeError(`TOC entry '${key}' has invalid offset`);
  }
  if (typeof length !== 'number' || !Number.isInteger(length) || length < 0) {
    throw new AhcrDecodeError(`TOC entry '${key}' has invalid length`);
  }
  const compression =
    typeof rec['compression'] === 'string' ? (rec['compression'] as CompressionKind) : undefined;
  const sha256 = typeof rec['sha256'] === 'string' ? rec['sha256'] : undefined;
  return {
    offset,
    length,
    ...(compression !== undefined ? { compression } : {}),
    ...(sha256 !== undefined ? { sha256 } : {}),
  };
}

function alignUp(value: number, alignment: number): number {
  const rem = value % alignment;
  return rem === 0 ? value : value + (alignment - rem);
}

export interface EncodeAhcrOptions {
  /** Gzip-compress the trailer TOC JSON (default: false). */
  compressToc?: boolean;
  /** Optional compression metadata recorded per TOC entry. */
  compression?: CompressionKind;
}

export interface EncodeAhcrResult {
  bytes: Uint8Array;
  header: AhcrHeader;
  toc: AhcrToc;
  /** Updated manifest with container_offset and container_length populated on every chunk. */
  manifest: ReplayManifest;
}

/**
 * Pack a `ReplayManifest` and its referenced binary blobs into a spec-compliant
 * single-file `.ahrc` (`AHCR` v1) container with 4 KiB-aligned blobs and a
 * range-addressable trailer TOC.
 */
export async function encodeAhcrContainer(
  manifest: ReplayManifest,
  blobs: Map<string, Uint8Array>,
  options: EncodeAhcrOptions = {},
): Promise<EncodeAhcrResult> {
  const compressToc = options.compressToc ?? false;
  const encoder = new TextEncoder();

  // Deep-clone manifest so we can populate container_offset / container_length deterministically.
  const packedManifest: ReplayManifest = JSON.parse(JSON.stringify(manifest)) as ReplayManifest;
  packedManifest.container = {
    ...packedManifest.container,
    mode: 'ahrc',
  };

  // Deterministic ordering of blob keys.
  const sortedKeys = Array.from(blobs.keys()).sort();

  let cursor = alignUp(AHCR_HEADER_SIZE, AHCR_BLOB_ALIGNMENT);
  const blobPlacements: Array<{ key: string; offset: number; data: Uint8Array }> = [];
  const entries: Record<string, AhcrTocEntry> = {};

  for (const key of sortedKeys) {
    const data = blobs.get(key)!;
    const offset = alignUp(cursor, AHCR_BLOB_ALIGNMENT);
    blobPlacements.push({ key, offset, data });
    entries[key] = {
      offset,
      length: data.byteLength,
      ...(options.compression !== undefined ? { compression: options.compression } : {}),
    };
    cursor = offset + data.byteLength;
  }

  // Stamp container_offset / container_length into manifest sessions.
  for (const session of packedManifest.sessions) {
    for (const chunk of session.frame_chunks) {
      const entry =
        (chunk.path !== undefined ? entries[chunk.path] : undefined) ?? entries[chunk.chunk_id];
      if (entry) {
        chunk.container_offset = entry.offset;
        chunk.container_length = entry.length;
      }
    }
    if (session.throughput_series) {
      const tsEntry = entries[session.throughput_series.chunk_ref];
      if (tsEntry) {
        session.throughput_series.container_offset = tsEntry.offset;
        session.throughput_series.container_length = tsEntry.length;
      }
    }
  }

  const manifestOffset = alignUp(cursor, AHCR_BLOB_ALIGNMENT);
  const manifestBytes = encoder.encode(JSON.stringify(packedManifest));
  const manifestLength = manifestBytes.byteLength;

  const toc: AhcrToc = {
    manifest_offset: manifestOffset,
    manifest_length: manifestLength,
    entries,
  };

  const rawTocBytes = encoder.encode(JSON.stringify(toc));
  const tocBytes = compressToc ? await gzipBytes(rawTocBytes) : rawTocBytes;
  const tocOffset = alignUp(manifestOffset + manifestLength, AHCR_BLOB_ALIGNMENT);
  const tocLength = tocBytes.byteLength;

  const totalSize = tocOffset + tocLength;
  const out = new Uint8Array(totalSize);
  const view = new DataView(out.buffer, out.byteOffset, out.byteLength);

  // Write 24-byte AHCR v1 header.
  out[0] = AHCR_MAGIC[0];
  out[1] = AHCR_MAGIC[1];
  out[2] = AHCR_MAGIC[2];
  out[3] = AHCR_MAGIC[3];
  view.setUint16(4, AHCR_VERSION, true);
  const flags = compressToc ? AHCR_FLAG_TOC_GZIP : 0;
  view.setUint16(6, flags, true);
  view.setBigUint64(8, BigInt(tocOffset), true);
  view.setBigUint64(16, BigInt(tocLength), true);

  for (const placement of blobPlacements) {
    out.set(placement.data, placement.offset);
  }
  out.set(manifestBytes, manifestOffset);
  out.set(tocBytes, tocOffset);

  return {
    bytes: out,
    header: { version: AHCR_VERSION, flags, tocOffset, tocLength },
    toc,
    manifest: packedManifest,
  };
}

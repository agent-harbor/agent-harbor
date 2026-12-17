/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Dual-mode chunk loader supporting both unpacked static directory bundles and
 * single-file `.ahrc` (`AHCR` v1) HTTP `Range` bundles, backed by a bounded
 * 256 MB LRU chunk cache and async WebWorker decode pool (`ICSR-AREQ2`, `ICSR-AREQ10`).
 */

import {
  decodeMedLodRasterForTime,
  seekAhcfChunk,
  type MedLodRaster,
  type ParsedAhcfChunk,
  type TerminalCellGrid,
} from '../codec/ahcf';
import { AHCR_HEADER_SIZE, parseAhcrHeader, parseAhcrToc, type AhcrToc } from '../codec/ahcr';
import {
  parseReplayManifest,
  type CompressionKind,
  type FrameChunkDescriptor,
  type ReplayManifest,
  type SessionEntry,
} from '../codec/manifest';
import {
  decodeThroughputSeries,
  sampleThroughputSeries,
  type ThroughputSample,
} from '../codec/throughput';
import { ChunkLruCache, DEFAULT_CHUNK_CACHE_MAX_BYTES, type LruCacheStats } from './lru-cache';
import {
  DecodeWorkerPool,
  type CustomDecompressor,
  type DecodeWorkerPoolOptions,
} from './worker-pool';

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export interface ChunkLoaderOptions extends DecodeWorkerPoolOptions {
  /** Custom fetch implementation (defaults to globalThis.fetch). */
  fetchImpl?: FetchLike;
  /** Bounded LRU cache memory limit in bytes (default: 256 MiB). */
  maxCacheBytes?: number;
  /** Verify SHA-256 digests of fetched chunks when non-empty sha256 is present (default: false). */
  verifySha256?: boolean;
  /** Preload compact throughput_series for all sessions on open (default: true). */
  preloadThroughput?: boolean;
}

interface ByteTransport {
  readonly mode: 'directory' | 'ahrc';
  fetchByPath(path: string): Promise<Uint8Array>;
  fetchRange(offset: number, length: number): Promise<Uint8Array>;
}

function resolveRelativeUrl(baseUrl: string, relativePath: string): string {
  if (/^https?:\/\//i.test(relativePath) || relativePath.startsWith('/')) {
    return relativePath;
  }
  const normalizedBase = baseUrl.endsWith('/') ? baseUrl : `${baseUrl}/`;
  return `${normalizedBase}${relativePath.replace(/^\.\//, '')}`;
}

function dirnameUrl(manifestUrl: string): string {
  const qIdx = manifestUrl.indexOf('?');
  const clean = qIdx >= 0 ? manifestUrl.slice(0, qIdx) : manifestUrl;
  const slashIdx = clean.lastIndexOf('/');
  return slashIdx >= 0 ? clean.slice(0, slashIdx + 1) : './';
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  if (typeof crypto === 'undefined' || !crypto.subtle) {
    throw new Error('WebCrypto subtle.digest is unavailable for SHA-256 verification');
  }
  const digest = await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>);
  const arr = new Uint8Array(digest);
  let hex = '';
  for (let i = 0; i < arr.length; i++) {
    hex += arr[i]!.toString(16).padStart(2, '0');
  }
  return hex;
}

function createHttpDirectoryTransport(baseUrl: string, fetchImpl: FetchLike): ByteTransport {
  return {
    mode: 'directory',
    async fetchByPath(path: string): Promise<Uint8Array> {
      const url = resolveRelativeUrl(baseUrl, path);
      const res = await fetchImpl(url, { method: 'GET' });
      if (!res.ok) {
        throw new Error(`HTTP ${res.status} fetching directory asset '${url}'`);
      }
      return new Uint8Array(await res.arrayBuffer());
    },
    async fetchRange(): Promise<Uint8Array> {
      throw new Error('Byte-range fetches are not supported on directory transport');
    },
  };
}

function createHttpAhrcTransport(ahrcUrl: string, fetchImpl: FetchLike): ByteTransport {
  return {
    mode: 'ahrc',
    async fetchByPath(): Promise<Uint8Array> {
      throw new Error('Path fetches require TOC resolution on .ahrc transport');
    },
    async fetchRange(offset: number, length: number): Promise<Uint8Array> {
      if (length === 0) return new Uint8Array(0);
      const endInclusive = offset + length - 1;
      const res = await fetchImpl(ahrcUrl, {
        method: 'GET',
        headers: {
          Range: `bytes=${offset}-${endInclusive}`,
        },
      });
      if (res.status === 206) {
        const buf = new Uint8Array(await res.arrayBuffer());
        if (buf.byteLength !== length) {
          throw new Error(
            `Short HTTP 206 range response for bytes=${offset}-${endInclusive}: expected ${length}, got ${buf.byteLength}`,
          );
        }
        return buf;
      }
      if (res.status === 200) {
        // Fallback if server ignored Range and returned the full container.
        const full = new Uint8Array(await res.arrayBuffer());
        if (offset + length > full.byteLength) {
          throw new Error(
            `Range bytes=${offset}-${endInclusive} exceeds container size ${full.byteLength}`,
          );
        }
        return full.slice(offset, offset + length);
      }
      throw new Error(`HTTP ${res.status} fetching .ahrc range bytes=${offset}-${endInclusive}`);
    },
  };
}

function createMemoryDirectoryTransport(files: ReadonlyMap<string, Uint8Array>): ByteTransport {
  return {
    mode: 'directory',
    async fetchByPath(path: string): Promise<Uint8Array> {
      const normalized = path.replace(/^\.\//, '');
      const data = files.get(normalized) ?? files.get(path);
      if (!data) {
        throw new Error(`In-memory directory missing asset '${path}'`);
      }
      return data;
    },
    async fetchRange(): Promise<Uint8Array> {
      throw new Error('Byte-range fetches are not supported on memory directory transport');
    },
  };
}

function createMemoryAhrcTransport(containerBytes: Uint8Array): ByteTransport {
  return {
    mode: 'ahrc',
    async fetchByPath(): Promise<Uint8Array> {
      throw new Error('Path fetches require TOC resolution on .ahrc transport');
    },
    async fetchRange(offset: number, length: number): Promise<Uint8Array> {
      if (offset < 0 || length < 0 || offset + length > containerBytes.byteLength) {
        throw new Error(
          `In-memory .ahrc range [${offset}, ${offset + length}) out of bounds (${containerBytes.byteLength})`,
        );
      }
      return containerBytes.subarray(offset, offset + length);
    },
  };
}

export class ChunkLoader {
  readonly manifest: ReplayManifest;
  readonly toc: AhcrToc | null;

  private readonly transport: ByteTransport;
  private readonly cache: ChunkLruCache<ParsedAhcfChunk>;
  private readonly workerPool: DecodeWorkerPool;
  private readonly verifySha256: boolean;
  private readonly sessionsById = new Map<string, SessionEntry>();
  private readonly throughputBySession = new Map<string, Uint32Array>();
  private readonly inFlightChunks = new Map<string, Promise<ParsedAhcfChunk>>();

  private constructor(
    manifest: ReplayManifest,
    transport: ByteTransport,
    toc: AhcrToc | null,
    options: ChunkLoaderOptions,
  ) {
    this.manifest = manifest;
    this.transport = transport;
    this.toc = toc;
    this.verifySha256 = options.verifySha256 ?? false;
    this.cache = new ChunkLruCache<ParsedAhcfChunk>({
      maxBytes: options.maxCacheBytes ?? DEFAULT_CHUNK_CACHE_MAX_BYTES,
    });
    this.workerPool = new DecodeWorkerPool({
      ...(options.concurrency !== undefined ? { concurrency: options.concurrency } : {}),
      ...(options.useWebWorkers !== undefined ? { useWebWorkers: options.useWebWorkers } : {}),
      ...(options.workerFactory !== undefined ? { workerFactory: options.workerFactory } : {}),
      ...(options.customDecompressors !== undefined
        ? {
            customDecompressors: options.customDecompressors as Partial<
              Record<CompressionKind, CustomDecompressor>
            >,
          }
        : {}),
    });

    for (const session of manifest.sessions) {
      this.sessionsById.set(session.session_id, session);
    }
  }

  /**
   * Open a replay bundle from a URL, auto-detecting single-file `.ahrc`
   * containers (`*.ahrc`) vs unpacked directory manifests (`replay-manifest.json`
   * or REST `/manifest` endpoints).
   */
  static async fromUrl(url: string, options: ChunkLoaderOptions = {}): Promise<ChunkLoader> {
    const clean = url.split(/[?#]/, 1)[0] ?? url;
    if (clean.toLowerCase().endsWith('.ahrc')) {
      return ChunkLoader.fromAhrcUrl(url, options);
    }
    return ChunkLoader.fromDirectoryUrl(url, options);
  }

  /**
   * Open an unpacked static directory bundle from its `replay-manifest.json` URL.
   */
  static async fromDirectoryUrl(
    manifestUrl: string,
    options: ChunkLoaderOptions = {},
  ): Promise<ChunkLoader> {
    const fetchImpl: FetchLike = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
    const res = await fetchImpl(manifestUrl, { method: 'GET' });
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} loading manifest '${manifestUrl}'`);
    }
    const manifestText = await res.text();
    const manifest = parseReplayManifest(manifestText);
    const transport = createHttpDirectoryTransport(dirnameUrl(manifestUrl), fetchImpl);
    const loader = new ChunkLoader(manifest, transport, null, options);
    if (options.preloadThroughput ?? true) {
      await loader.preloadThroughputSeries();
    }
    return loader;
  }

  /**
   * Open a single-file `.ahrc` (`AHCR` v1) bundle over static HTTP using
   * two initial `Range` requests (header -> TOC -> manifest).
   */
  static async fromAhrcUrl(
    ahrcUrl: string,
    options: ChunkLoaderOptions = {},
  ): Promise<ChunkLoader> {
    const fetchImpl: FetchLike = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
    const transport = createHttpAhrcTransport(ahrcUrl, fetchImpl);
    return ChunkLoader.openAhrcTransport(transport, options);
  }

  /**
   * Create a loader backed by an in-memory map of directory files.
   */
  static async fromMemoryDirectory(
    manifest: ReplayManifest,
    files: ReadonlyMap<string, Uint8Array>,
    options: ChunkLoaderOptions = {},
  ): Promise<ChunkLoader> {
    const transport = createMemoryDirectoryTransport(files);
    const loader = new ChunkLoader(manifest, transport, null, options);
    if (options.preloadThroughput ?? true) {
      await loader.preloadThroughputSeries();
    }
    return loader;
  }

  /**
   * Create a loader backed by an in-memory `.ahrc` (`AHCR` v1) container buffer.
   */
  static async fromMemoryAhrc(
    containerBytes: Uint8Array,
    options: ChunkLoaderOptions = {},
  ): Promise<ChunkLoader> {
    const transport = createMemoryAhrcTransport(containerBytes);
    return ChunkLoader.openAhrcTransport(transport, options);
  }

  private static async openAhrcTransport(
    transport: ByteTransport,
    options: ChunkLoaderOptions,
  ): Promise<ChunkLoader> {
    const headerBytes = await transport.fetchRange(0, AHCR_HEADER_SIZE);
    const header = parseAhcrHeader(headerBytes);
    const tocBytes = await transport.fetchRange(header.tocOffset, header.tocLength);
    const toc = await parseAhcrToc(tocBytes, header.flags);
    const manifestBytes = await transport.fetchRange(toc.manifest_offset, toc.manifest_length);
    const manifestText = new TextDecoder('utf-8', { fatal: true }).decode(manifestBytes);
    const manifest = parseReplayManifest(manifestText);
    const loader = new ChunkLoader(manifest, transport, toc, options);
    if (options.preloadThroughput ?? true) {
      await loader.preloadThroughputSeries();
    }
    return loader;
  }

  getSession(sessionId: string): SessionEntry | undefined {
    return this.sessionsById.get(sessionId);
  }

  setPlayheadTsMs(tsMs: number | null): void {
    this.cache.setPlayheadTsMs(tsMs);
  }

  getCacheStats(): LruCacheStats {
    return this.cache.getStats();
  }

  /**
   * Preload compact Far-LOD throughput series for every session so Far-LOD
   * constellation rendering is immediately synchronous (`O(1)`).
   *
   * In `.ahrc` mode, contiguous/nearby throughput entries are coalesced into a
   * minimal set of HTTP `Range` requests so 250-session bundles hydrate in
   * 1–2 round-trips instead of 250 separate fetches (`ICSR-AREQ10`).
   */
  async preloadThroughputSeries(): Promise<void> {
    if (this.transport.mode === 'ahrc') {
      interface ResolvedRangeItem {
        sessionId: string;
        offset: number;
        length: number;
      }
      const items: ResolvedRangeItem[] = [];
      for (const session of this.manifest.sessions) {
        const ref = session.throughput_series;
        if (!ref) continue;
        let offset = ref.container_offset;
        let length = ref.container_length;
        if (offset === undefined || length === undefined || length <= 0) {
          const tocEntry = this.toc?.entries[ref.chunk_ref];
          if (!tocEntry) {
            throw new Error(`Asset '${ref.chunk_ref}' not found in .ahrc TOC`);
          }
          offset = tocEntry.offset;
          length = tocEntry.length;
        }
        items.push({ sessionId: session.session_id, offset, length });
      }
      if (items.length === 0) return;

      items.sort((a, b) => a.offset - b.offset);

      const MAX_GAP_BYTES = 16 * 1024;
      const MAX_BATCH_BYTES = 4 * 1024 * 1024;

      interface RangeBatch {
        start: number;
        end: number;
        entries: ResolvedRangeItem[];
      }
      const batches: RangeBatch[] = [];
      for (const item of items) {
        const itemEnd = item.offset + item.length;
        const current = batches[batches.length - 1];
        if (
          current &&
          item.offset <= current.end + MAX_GAP_BYTES &&
          Math.max(current.end, itemEnd) - current.start <= MAX_BATCH_BYTES
        ) {
          current.end = Math.max(current.end, itemEnd);
          current.entries.push(item);
        } else {
          batches.push({ start: item.offset, end: itemEnd, entries: [item] });
        }
      }

      await Promise.all(
        batches.map(async batch => {
          const buf = await this.transport.fetchRange(batch.start, batch.end - batch.start);
          for (const entry of batch.entries) {
            const relStart = entry.offset - batch.start;
            const slice = buf.subarray(relStart, relStart + entry.length);
            this.throughputBySession.set(entry.sessionId, decodeThroughputSeries(slice));
          }
        }),
      );
      return;
    }

    const tasks: Promise<void>[] = [];
    for (const session of this.manifest.sessions) {
      const ref = session.throughput_series;
      if (!ref) continue;
      tasks.push(
        (async () => {
          const bytes = await this.fetchAssetBytes(
            ref.chunk_ref,
            ref.container_offset,
            ref.container_length,
          );
          this.throughputBySession.set(session.session_id, decodeThroughputSeries(bytes));
        })(),
      );
    }
    await Promise.all(tasks);
  }

  /**
   * O(1) Far-LOD throughput sampling for `sessionId` at `targetTsMs`.
   */
  sampleSessionFar(sessionId: string, targetTsMs: number): ThroughputSample {
    const session = this.sessionsById.get(sessionId);
    if (!session || !session.throughput_series) {
      return { bytesPerSec: 0, normalizedHeat: 0 };
    }
    const series = this.throughputBySession.get(sessionId);
    return sampleThroughputSeries(
      series,
      session.throughput_series.bucket_ms,
      session.started_at_ms,
      targetTsMs,
    );
  }

  /**
   * Locate the `FrameChunkDescriptor` covering `targetTsMs` for `sessionId`
   * using binary search (clamping to first/last chunk within the session).
   */
  findChunkDescriptor(sessionId: string, targetTsMs: number): FrameChunkDescriptor | null {
    const session = this.sessionsById.get(sessionId);
    if (!session || session.frame_chunks.length === 0) return null;

    const chunks = session.frame_chunks;
    if (targetTsMs <= chunks[0]!.start_ms) return chunks[0]!;
    const last = chunks[chunks.length - 1]!;
    if (targetTsMs >= last.start_ms) return last;

    let lo = 0;
    let hi = chunks.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >>> 1;
      if (chunks[mid]!.start_ms <= targetTsMs) {
        lo = mid;
      } else {
        hi = mid - 1;
      }
    }
    return chunks[lo]!;
  }

  /**
   * Load and decode a binary `AHCF` v1 frame chunk, reusing the bounded LRU
   * cache and deduplicating concurrent in-flight loads.
   */
  async loadChunk(descriptor: FrameChunkDescriptor): Promise<ParsedAhcfChunk> {
    const cacheKey = descriptor.chunk_id;
    const cached = this.cache.get(cacheKey);
    if (cached) {
      return cached;
    }

    const existingPromise = this.inFlightChunks.get(cacheKey);
    if (existingPromise) {
      return existingPromise;
    }

    const promise = (async () => {
      const rawBytes = await this.fetchAssetBytes(
        descriptor.path ?? descriptor.chunk_id,
        descriptor.container_offset,
        descriptor.container_length,
      );

      if (this.verifySha256 && descriptor.sha256.length === 64) {
        const actual = await sha256Hex(rawBytes);
        if (actual !== descriptor.sha256.toLowerCase()) {
          throw new Error(
            `SHA-256 mismatch for chunk '${descriptor.chunk_id}': expected ${descriptor.sha256}, got ${actual}`,
          );
        }
      }

      const tocEntry =
        this.toc?.entries[descriptor.path ?? ''] ?? this.toc?.entries[descriptor.chunk_id];
      const compression: CompressionKind =
        tocEntry?.compression ?? this.manifest.container.compression;

      const parsed = await this.workerPool.decode(rawBytes, compression);
      this.cache.set(cacheKey, parsed, {
        byteLength: parsed.bytes.byteLength,
        startMs: descriptor.start_ms,
        endMs: descriptor.end_ms,
      });
      return parsed;
    })();

    this.inFlightChunks.set(cacheKey, promise);
    try {
      return await promise;
    } finally {
      this.inFlightChunks.delete(cacheKey);
    }
  }

  /**
   * Close-LOD seek: loads the covering `AHCF` chunk and performs `O(log K)`
   * keyframe binary search + sparse row-delta application up to `targetTsMs`.
   */
  async seekSessionClose(
    sessionId: string,
    targetTsMs: number,
    reuseGrid?: TerminalCellGrid,
  ): Promise<TerminalCellGrid | null> {
    const descriptor = this.findChunkDescriptor(sessionId, targetTsMs);
    if (!descriptor) return null;
    const chunk = await this.loadChunk(descriptor);
    if (chunk.keyframes.length === 0) return null;
    return seekAhcfChunk(chunk, targetTsMs, reuseGrid);
  }

  /**
   * Medium-LOD seek: loads the covering `AHCF` chunk and extracts only the
   * nearest keyframe's `MedLodRaster`, skipping full Close-LOD cell unpacking.
   */
  async seekSessionMedium(sessionId: string, targetTsMs: number): Promise<MedLodRaster | null> {
    const descriptor = this.findChunkDescriptor(sessionId, targetTsMs);
    if (!descriptor) return null;
    const chunk = await this.loadChunk(descriptor);
    if (chunk.keyframes.length === 0) return null;
    return decodeMedLodRasterForTime(chunk, targetTsMs);
  }

  /**
   * Prefetch chunks intersecting `[targetTsMs, targetTsMs + windowMs]` for the
   * specified sessions (or all active sessions if omitted).
   */
  async prefetchWindow(
    targetTsMs: number,
    windowMs: number,
    sessionIds?: readonly string[],
  ): Promise<void> {
    this.cache.setPlayheadTsMs(targetTsMs);
    const endWindowMs = targetTsMs + Math.max(0, windowMs);
    const sessions = sessionIds
      ? sessionIds
          .map(id => this.sessionsById.get(id))
          .filter((s): s is SessionEntry => s !== undefined)
      : this.manifest.sessions;

    const loads: Promise<unknown>[] = [];
    for (const session of sessions) {
      for (const chunk of session.frame_chunks) {
        if (chunk.end_ms >= targetTsMs && chunk.start_ms <= endWindowMs) {
          if (!this.cache.has(chunk.chunk_id)) {
            loads.push(this.loadChunk(chunk));
          }
        }
      }
    }
    await Promise.all(loads);
  }

  dispose(): void {
    this.workerPool.dispose();
    this.cache.clear();
    this.inFlightChunks.clear();
  }

  private async fetchAssetBytes(
    assetPath: string,
    containerOffset?: number,
    containerLength?: number,
  ): Promise<Uint8Array> {
    if (this.transport.mode === 'ahrc') {
      if (containerOffset !== undefined && containerLength !== undefined && containerLength > 0) {
        return this.transport.fetchRange(containerOffset, containerLength);
      }
      const entry = this.toc?.entries[assetPath];
      if (!entry) {
        throw new Error(`Asset '${assetPath}' not found in .ahrc TOC`);
      }
      return this.transport.fetchRange(entry.offset, entry.length);
    }
    return this.transport.fetchByPath(assetPath);
  }
}

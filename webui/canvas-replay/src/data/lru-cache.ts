/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Bounded memory LRU cache for decoded binary frame chunks (default 256 MB),
 * supporting both classic LRU and playhead-distance-aware eviction per
 * `specs/Infinite-Canvas-Session-Replay.md` §7.1.
 */

export const DEFAULT_CHUNK_CACHE_MAX_BYTES = 256 * 1024 * 1024; // 256 MiB

export interface LruCacheEntryMeta {
  /** Memory weight in bytes. */
  byteLength: number;
  /** Optional temporal span [startMs, endMs] for distance-aware eviction. */
  startMs?: number;
  endMs?: number;
}

interface InternalEntry<T> {
  key: string;
  value: T;
  byteLength: number;
  startMs?: number;
  endMs?: number;
  lastAccessSeq: number;
}

export interface LruCacheStats {
  maxBytes: number;
  currentBytes: number;
  entryCount: number;
  hits: number;
  misses: number;
  evictions: number;
}

export class ChunkLruCache<T> {
  private readonly maxBytes: number;
  private readonly map = new Map<string, InternalEntry<T>>();
  private currentBytes = 0;
  private accessSeq = 0;
  private hits = 0;
  private misses = 0;
  private evictions = 0;
  private playheadTsMs: number | null = null;
  private readonly onEvict: ((key: string, value: T) => void) | undefined;

  constructor(
    options: {
      maxBytes?: number;
      onEvict?: (key: string, value: T) => void;
    } = {},
  ) {
    const maxBytes = options.maxBytes ?? DEFAULT_CHUNK_CACHE_MAX_BYTES;
    if (!Number.isFinite(maxBytes) || maxBytes < 0) {
      throw new Error(
        `ChunkLruCache maxBytes must be a non-negative finite number, got ${maxBytes}`,
      );
    }
    this.maxBytes = maxBytes;
    this.onEvict = options.onEvict;
  }

  /**
   * Update the active playhead timestamp (ms). When set, eviction prefers
   * evicting chunks temporally furthest from `playheadTsMs`, breaking ties by
   * least-recently-used order.
   */
  setPlayheadTsMs(tsMs: number | null): void {
    this.playheadTsMs = tsMs;
  }

  get(key: string): T | undefined {
    const entry = this.map.get(key);
    if (!entry) {
      this.misses++;
      return undefined;
    }
    this.hits++;
    entry.lastAccessSeq = ++this.accessSeq;
    // Refresh Map insertion order for O(1) classic LRU iteration.
    this.map.delete(key);
    this.map.set(key, entry);
    return entry.value;
  }

  peek(key: string): T | undefined {
    return this.map.get(key)?.value;
  }

  has(key: string): boolean {
    return this.map.has(key);
  }

  set(key: string, value: T, meta: LruCacheEntryMeta): void {
    const byteLength = Math.max(0, Math.floor(meta.byteLength));
    const existing = this.map.get(key);
    if (existing) {
      this.currentBytes -= existing.byteLength;
      this.map.delete(key);
    }

    // If a single entry exceeds the entire budget, do not retain it (evict nothing extra).
    if (this.maxBytes === 0 || byteLength > this.maxBytes) {
      return;
    }

    this.evictToFit(byteLength);

    const entry: InternalEntry<T> = {
      key,
      value,
      byteLength,
      ...(meta.startMs !== undefined ? { startMs: meta.startMs } : {}),
      ...(meta.endMs !== undefined ? { endMs: meta.endMs } : {}),
      lastAccessSeq: ++this.accessSeq,
    };
    this.map.set(key, entry);
    this.currentBytes += byteLength;
  }

  delete(key: string): boolean {
    const existing = this.map.get(key);
    if (!existing) return false;
    this.map.delete(key);
    this.currentBytes -= existing.byteLength;
    return true;
  }

  clear(): void {
    if (this.onEvict) {
      for (const entry of this.map.values()) {
        this.onEvict(entry.key, entry.value);
      }
    }
    this.map.clear();
    this.currentBytes = 0;
  }

  keys(): string[] {
    return Array.from(this.map.keys());
  }

  getStats(): LruCacheStats {
    return {
      maxBytes: this.maxBytes,
      currentBytes: this.currentBytes,
      entryCount: this.map.size,
      hits: this.hits,
      misses: this.misses,
      evictions: this.evictions,
    };
  }

  private distanceToPlayhead(entry: InternalEntry<T>, playheadTsMs: number): number {
    if (entry.startMs === undefined || entry.endMs === undefined) {
      return Number.POSITIVE_INFINITY;
    }
    if (playheadTsMs >= entry.startMs && playheadTsMs <= entry.endMs) {
      return 0;
    }
    return playheadTsMs < entry.startMs ? entry.startMs - playheadTsMs : playheadTsMs - entry.endMs;
  }

  private pickEvictionVictim(): InternalEntry<T> | undefined {
    if (this.map.size === 0) return undefined;

    if (this.playheadTsMs === null) {
      // Classic O(1) LRU: oldest entry is first in Map insertion order.
      return this.map.values().next().value;
    }

    const playhead = this.playheadTsMs;
    let victim: InternalEntry<T> | undefined;
    let worstDist = -1;

    for (const entry of this.map.values()) {
      const dist = this.distanceToPlayhead(entry, playhead);
      if (
        !victim ||
        dist > worstDist ||
        (dist === worstDist && entry.lastAccessSeq < victim.lastAccessSeq)
      ) {
        victim = entry;
        worstDist = dist;
      }
    }
    return victim;
  }

  private evictToFit(incomingBytes: number): void {
    while (this.currentBytes + incomingBytes > this.maxBytes && this.map.size > 0) {
      const victim = this.pickEvictionVictim();
      if (!victim) break;
      this.map.delete(victim.key);
      this.currentBytes -= victim.byteLength;
      this.evictions++;
      this.onEvict?.(victim.key, victim.value);
    }
  }
}

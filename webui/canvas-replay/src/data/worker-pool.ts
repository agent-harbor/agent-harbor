/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Bounded concurrency async decode pool supporting browser WebWorkers (default
 * 4 concurrent workers per §7.1) with automatic in-process async fallback for
 * Node/Vitest or environments without Web Workers.
 */

import { parseAhcfChunk, type ParsedAhcfChunk } from '../codec/ahcf';
import type { CompressionKind } from '../codec/manifest';
import type {
  DecodeWorkerErrorResponse,
  DecodeWorkerRequest,
  DecodeWorkerResponse,
} from './decode-worker';

export type CustomDecompressor = (bytes: Uint8Array) => Promise<Uint8Array> | Uint8Array;

export interface WorkerLike {
  onmessage: ((event: { data: DecodeWorkerResponse | DecodeWorkerErrorResponse }) => void) | null;
  onerror: ((event: { message?: string }) => void) | null;
  postMessage(message: DecodeWorkerRequest, transfer?: Transferable[]): void;
  terminate(): void;
}

export interface DecodeWorkerPoolOptions {
  /** Max concurrent decode tasks (default: 4). */
  concurrency?: number;
  /** Enable real WebWorker execution when a workerFactory is supplied (default: false unless workerFactory given). */
  useWebWorkers?: boolean;
  /** Factory creating a dedicated decode worker (e.g. `() => new Worker(new URL('./decode-worker.ts', import.meta.url), { type: 'module' })`). */
  workerFactory?: () => WorkerLike;
  /** Optional custom decompressors (e.g. WASM zstd or brotli decoder). */
  customDecompressors?: Partial<Record<CompressionKind, CustomDecompressor>>;
}

interface PendingJob {
  bytes: Uint8Array;
  compression: CompressionKind;
  resolve: (chunk: ParsedAhcfChunk) => void;
  reject: (err: Error) => void;
}

interface WorkerSlot {
  worker: WorkerLike;
  busy: boolean;
  activeJobId: number | null;
  activeResolve: ((chunk: ParsedAhcfChunk) => void) | null;
  activeReject: ((err: Error) => void) | null;
}

export async function decompressChunkBytes(
  bytes: Uint8Array,
  compression: CompressionKind,
  customDecompressors?: Partial<Record<CompressionKind, CustomDecompressor>>,
): Promise<Uint8Array> {
  if (compression === 'none') {
    return bytes;
  }
  const custom = customDecompressors?.[compression];
  if (custom) {
    return await custom(bytes);
  }
  if (compression === 'gzip' || compression === 'deflate') {
    if (typeof DecompressionStream === 'undefined') {
      throw new Error(`DecompressionStream unavailable for '${compression}' compression`);
    }
    const stream = new Blob([bytes as Uint8Array<ArrayBuffer>])
      .stream()
      .pipeThrough(new DecompressionStream(compression));
    const ab = await new Response(stream).arrayBuffer();
    return new Uint8Array(ab);
  }
  throw new Error(
    `No decompressor configured for '${compression}' chunks; register customDecompressors.${compression}`,
  );
}

export class DecodeWorkerPool {
  private readonly concurrency: number;
  private readonly customDecompressors:
    | Partial<Record<CompressionKind, CustomDecompressor>>
    | undefined;
  private readonly workerSlots: WorkerSlot[] = [];
  private readonly queue: PendingJob[] = [];
  private inFlightInProcess = 0;
  private nextJobId = 1;
  private disposed = false;

  constructor(options: DecodeWorkerPoolOptions = {}) {
    this.concurrency = Math.max(1, Math.floor(options.concurrency ?? 4));
    this.customDecompressors = options.customDecompressors;

    const shouldUseWorkers = options.useWebWorkers ?? options.workerFactory !== undefined;

    if (shouldUseWorkers && options.workerFactory) {
      for (let i = 0; i < this.concurrency; i++) {
        const worker = options.workerFactory();
        const slot: WorkerSlot = {
          worker,
          busy: false,
          activeJobId: null,
          activeResolve: null,
          activeReject: null,
        };
        worker.onmessage = event => {
          const msg = event.data;
          const resolve = slot.activeResolve;
          const reject = slot.activeReject;
          slot.busy = false;
          slot.activeJobId = null;
          slot.activeResolve = null;
          slot.activeReject = null;

          if (msg.ok) {
            try {
              const parsed = parseAhcfChunk(new Uint8Array(msg.decompressedBytes));
              resolve?.(parsed);
            } catch (err) {
              reject?.(err instanceof Error ? err : new Error(String(err)));
            }
          } else {
            reject?.(new Error(msg.error));
          }
          this.pump();
        };
        worker.onerror = event => {
          const reject = slot.activeReject;
          slot.busy = false;
          slot.activeJobId = null;
          slot.activeResolve = null;
          slot.activeReject = null;
          reject?.(new Error(event.message ?? 'Decode worker crashed'));
          this.pump();
        };
        this.workerSlots.push(slot);
      }
    }
  }

  get workerCount(): number {
    return this.workerSlots.length;
  }

  get maxConcurrency(): number {
    return this.concurrency;
  }

  decode(bytes: Uint8Array, compression: CompressionKind = 'none'): Promise<ParsedAhcfChunk> {
    if (this.disposed) {
      return Promise.reject(new Error('DecodeWorkerPool has been disposed'));
    }
    return new Promise<ParsedAhcfChunk>((resolve, reject) => {
      this.queue.push({ bytes, compression, resolve, reject });
      this.pump();
    });
  }

  dispose(): void {
    this.disposed = true;
    while (this.queue.length > 0) {
      const job = this.queue.shift()!;
      job.reject(new Error('DecodeWorkerPool disposed before job started'));
    }
    for (const slot of this.workerSlots) {
      slot.activeReject?.(new Error('DecodeWorkerPool disposed'));
      slot.activeResolve = null;
      slot.activeReject = null;
      slot.worker.terminate();
    }
    this.workerSlots.length = 0;
  }

  private canRunInWorker(compression: CompressionKind): boolean {
    if (this.workerSlots.length === 0) return false;
    if (this.customDecompressors?.[compression]) return false;
    return compression === 'none' || compression === 'gzip' || compression === 'deflate';
  }

  private pump(): void {
    if (this.disposed) return;

    while (this.queue.length > 0) {
      const next = this.queue[0]!;
      if (this.canRunInWorker(next.compression)) {
        const freeSlot = this.workerSlots.find(s => !s.busy);
        if (!freeSlot) {
          return;
        }
        this.queue.shift();
        this.dispatchToWorker(freeSlot, next);
      } else {
        if (this.inFlightInProcess >= this.concurrency) {
          return;
        }
        this.queue.shift();
        this.dispatchInProcess(next);
      }
    }
  }

  private dispatchToWorker(slot: WorkerSlot, job: PendingJob): void {
    const id = this.nextJobId++;
    slot.busy = true;
    slot.activeJobId = id;
    slot.activeResolve = job.resolve;
    slot.activeReject = job.reject;

    // Copy into an owned transferable ArrayBuffer so the caller's view is never neutered.
    const ownedCopy = job.bytes.slice().buffer;
    slot.worker.postMessage({ id, bytes: ownedCopy, compression: job.compression }, [ownedCopy]);
  }

  private dispatchInProcess(job: PendingJob): void {
    this.inFlightInProcess++;
    void Promise.resolve()
      .then(async () => {
        const decompressed = await decompressChunkBytes(
          job.bytes,
          job.compression,
          this.customDecompressors,
        );
        return parseAhcfChunk(decompressed);
      })
      .then(
        parsed => {
          this.inFlightInProcess--;
          job.resolve(parsed);
          this.pump();
        },
        err => {
          this.inFlightInProcess--;
          job.reject(err instanceof Error ? err : new Error(String(err)));
          this.pump();
        },
      );
  }
}

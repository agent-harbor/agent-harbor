/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Dedicated browser WebWorker entrypoint for off-main-thread decompression and
 * AHCF v1 chunk parsing.
 */

import { parseAhcfChunk } from '../codec/ahcf';
import type { CompressionKind } from '../codec/manifest';

export interface DecodeWorkerRequest {
  id: number;
  bytes: ArrayBuffer;
  compression: CompressionKind;
}

export interface DecodeWorkerResponse {
  id: number;
  ok: true;
  decompressedBytes: ArrayBuffer;
}

export interface DecodeWorkerErrorResponse {
  id: number;
  ok: false;
  error: string;
}

async function decompressInWorker(
  bytes: Uint8Array,
  compression: CompressionKind,
): Promise<Uint8Array> {
  if (compression === 'none') {
    return bytes;
  }
  if (compression === 'gzip' || compression === 'deflate') {
    if (typeof DecompressionStream === 'undefined') {
      throw new Error(`DecompressionStream unavailable for '${compression}'`);
    }
    const stream = new Blob([bytes as Uint8Array<ArrayBuffer>])
      .stream()
      .pipeThrough(new DecompressionStream(compression));
    const ab = await new Response(stream).arrayBuffer();
    return new Uint8Array(ab);
  }
  throw new Error(`Unsupported built-in worker compression '${compression}'`);
}

interface WorkerGlobalLike {
  onmessage: ((event: MessageEvent<DecodeWorkerRequest>) => void) | null;
  postMessage(message: unknown, transfer?: Transferable[]): void;
}

const workerScope = globalThis as unknown as WorkerGlobalLike;

if (typeof workerScope.postMessage === 'function' && typeof window === 'undefined') {
  workerScope.onmessage = (event: MessageEvent<DecodeWorkerRequest>) => {
    const { id, bytes, compression } = event.data;
    void (async () => {
      try {
        const input = new Uint8Array(bytes);
        const decompressed = await decompressInWorker(input, compression);
        // Validate header + index table inside the worker before transferring back.
        parseAhcfChunk(decompressed);
        const outBuf =
          decompressed.byteOffset === 0 &&
          decompressed.byteLength === decompressed.buffer.byteLength
            ? (decompressed.buffer as ArrayBuffer)
            : decompressed.slice().buffer;
        const response: DecodeWorkerResponse = {
          id,
          ok: true,
          decompressedBytes: outBuf,
        };
        workerScope.postMessage(response, [outBuf]);
      } catch (err) {
        const errResp: DecodeWorkerErrorResponse = {
          id,
          ok: false,
          error: err instanceof Error ? err.message : String(err),
        };
        workerScope.postMessage(errResp);
      }
    })();
  };
}

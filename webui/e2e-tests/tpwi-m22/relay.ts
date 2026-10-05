/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * A minimal RFC 6455 relay plus a static server, for TPWI M22's browser run
 * (closing M21 residual 3).
 *
 * # Why this is hand-rolled rather than `ws`
 *
 * Because the point of the run is that the **browser** speaks a real WebSocket
 * to a real relay, and a server written here is one whose framing this
 * repository can audit — the same argument the Rust transport makes for
 * implementing SHA-1 inline. It is ~120 lines and it only has to do what the
 * browser does: accept one upgrade, read masked client text frames, write
 * unmasked server text frames.
 *
 * # What is real and what is not, stated rather than glossed
 *
 * * **Real**: the browser's `WebSocket`, the RFC 6455 handshake including the
 *   `Sec-WebSocket-Accept` transform, masked client frames off the wire, the
 *   embed iframe as a cross-document boundary, `window.postMessage` with
 *   structured clone, a real `MessageChannel` port pair, and the browser event
 *   loop.
 * * **Not real**: the agent's MCP client is an in-process function here rather
 *   than a second socket. M21 already drives that hop over a real socket
 *   (`t_mode_b_bridge_round_trips_over_a_real_socket`), and the thing a browser
 *   buys — asserting the result from the in-page handler's own record rather
 *   than from the client — does not involve it.
 */

import { createHash, randomBytes } from 'node:crypto';
import { createServer, type IncomingMessage, type Server } from 'node:http';
import type { Duplex } from 'node:stream';
import type { AddressInfo } from 'node:net';

/** The RFC 6455 §4.2.2 GUID. */
const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';

/** The subprotocol the relay speaks. */
export const RELAY_SUBPROTOCOL = 'ah.relay.v1';

/** `Sec-WebSocket-Accept` for a client key. */
export function secWebSocketAccept(key: string): string {
  return createHash('sha1')
    .update(key + WS_GUID)
    .digest('base64');
}

/** One decoded text frame, or `null` when the buffer holds no whole frame. */
function decodeTextFrame(buffer: Buffer): { text: string; consumed: number } | null {
  if (buffer.length < 2) return null;
  const fin = (buffer[0] & 0x80) !== 0;
  const opcode = buffer[0] & 0x0f;
  const masked = (buffer[1] & 0x80) !== 0;
  let length = buffer[1] & 0x7f;
  let offset = 2;
  if (length === 126) {
    if (buffer.length < 4) return null;
    length = buffer.readUInt16BE(2);
    offset = 4;
  } else if (length === 127) {
    if (buffer.length < 10) return null;
    const big = buffer.readBigUInt64BE(2);
    // A declared length over the ceiling is refused BEFORE a buffer for it
    // exists, which is the same axis-4 ordering the Rust transport documents.
    if (big > 1n << 20n) throw new Error(`a frame declares ${big} bytes, over the ceiling`);
    length = Number(big);
    offset = 10;
  }
  // RFC 6455 §5.3: a client MUST mask. A server that accepted an unmasked
  // client frame would accept a frame no conforming client sends.
  if (!masked) throw new Error('a client frame arrived unmasked, which RFC 6455 5.3 forbids');
  if (!fin || opcode === 0x0) throw new Error('a fragmented frame arrived');
  if (buffer.length < offset + 4 + length) return null;
  const key = buffer.subarray(offset, offset + 4);
  const payload = Buffer.from(buffer.subarray(offset + 4, offset + 4 + length));
  for (let index = 0; index < payload.length; index += 1) {
    payload[index] ^= key[index % 4];
  }
  if (opcode === 0x8) return { text: '', consumed: offset + 4 + length };
  if (opcode !== 0x1) throw new Error(`opcode 0x${opcode.toString(16)} is not implemented`);
  return { text: payload.toString('utf8'), consumed: offset + 4 + length };
}

/** Encode one unmasked server text frame. */
function encodeTextFrame(text: string): Buffer {
  const payload = Buffer.from(text, 'utf8');
  const head: number[] = [0x81];
  if (payload.length < 126) {
    head.push(payload.length);
  } else if (payload.length <= 0xffff) {
    head.push(126, payload.length >> 8, payload.length & 0xff);
  } else {
    const extended = Buffer.alloc(8);
    extended.writeBigUInt64BE(BigInt(payload.length));
    head.push(127, ...extended);
  }
  return Buffer.concat([Buffer.from(head), payload]);
}

/** What the relay observed, readable after the run. */
export interface RelayObservations {
  /** Whether the upgrade was admitted. */
  upgraded: boolean;
  /** The subprotocol the client asked for. */
  requestedSubprotocol: string | null;
  /** Every JSON-RPC message the relay received from the page, in order. */
  fromPage: unknown[];
  /** Every message the relay sent to the page, in order. */
  toPage: unknown[];
  /** Refusals, rendered. */
  refusals: string[];
}

/** The relay, plus the static pages the browser loads from it. */
export interface Relay {
  /** `http://127.0.0.1:<port>`. */
  origin: string;
  /** What the relay observed. */
  observations: RelayObservations;
  /** Issue one `tools/call` as the agent's MCP client would. */
  call(id: string, tool: string, args: unknown, manifestHash: string): void;
  /** Resolve once a message matching `predicate` arrives from the page. */
  waitForPageMessage(
    predicate: (message: Record<string, unknown>) => boolean,
    timeoutMs?: number,
  ): Promise<Record<string, unknown>>;
  /** Stop. */
  close(): Promise<void>;
}

/** Start the relay and serve `pages` as static documents. */
export async function startRelay(
  pages: Record<string, { body: string; type: string }>,
): Promise<Relay> {
  const observations: RelayObservations = {
    upgraded: false,
    requestedSubprotocol: null,
    fromPage: [],
    toPage: [],
    refusals: [],
  };
  let socket: Duplex | null = null;
  const waiters: {
    predicate: (message: Record<string, unknown>) => boolean;
    resolve: (message: Record<string, unknown>) => void;
  }[] = [];

  const server: Server = createServer((request, response) => {
    const path = (request.url ?? '/').split('?')[0];
    const page = pages[path];
    if (!page) {
      response.writeHead(404, { 'content-type': 'text/plain' });
      response.end('no such page');
      return;
    }
    response.writeHead(200, {
      'content-type': page.type,
      // The host page and the embed document are served from ONE origin here,
      // which is a simplification stated rather than hidden: M3's origin split
      // is a deployment property and this run is about the browser's own
      // message plumbing. What the run does exercise is the cross-DOCUMENT
      // boundary — the iframe is a separate browsing context with its own
      // event loop, `MessageChannel` and structured clone — which is what M21
      // residual 3 says a Rust crate has none of.
      'cache-control': 'no-store',
    });
    response.end(page.body);
  });

  server.on('upgrade', (request: IncomingMessage, raw: Duplex) => {
    const key = request.headers['sec-websocket-key'];
    const requested = request.headers['sec-websocket-protocol'];
    observations.requestedSubprotocol = typeof requested === 'string' ? requested : null;
    if (typeof key !== 'string') {
      observations.refusals.push('the upgrade carried no Sec-WebSocket-Key');
      raw.end('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
      return;
    }
    raw.write(
      'HTTP/1.1 101 Switching Protocols\r\n' +
        'Upgrade: websocket\r\n' +
        'Connection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${secWebSocketAccept(key)}\r\n` +
        `Sec-WebSocket-Protocol: ${RELAY_SUBPROTOCOL}\r\n\r\n`,
    );
    observations.upgraded = true;
    socket = raw;
    let pending = Buffer.alloc(0);
    raw.on('data', (chunk: Buffer) => {
      pending = Buffer.concat([pending, chunk]);
      for (;;) {
        let frame: { text: string; consumed: number } | null;
        try {
          frame = decodeTextFrame(pending);
        } catch (error) {
          observations.refusals.push(String(error));
          raw.end();
          return;
        }
        if (!frame) return;
        pending = pending.subarray(frame.consumed);
        if (frame.text === '') continue;
        let message: Record<string, unknown>;
        try {
          message = JSON.parse(frame.text) as Record<string, unknown>;
        } catch {
          observations.refusals.push('a text frame was not JSON-RPC');
          continue;
        }
        observations.fromPage.push(message);
        for (let index = waiters.length - 1; index >= 0; index -= 1) {
          if (waiters[index].predicate(message)) {
            waiters[index].resolve(message);
            waiters.splice(index, 1);
          }
        }
      }
    });
    raw.on('error', error => observations.refusals.push(`socket error: ${String(error)}`));
  });

  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as AddressInfo;

  return {
    origin: `http://127.0.0.1:${port}`,
    observations,
    call(id, tool, args, manifestHash) {
      const message = {
        jsonrpc: '2.0',
        id,
        method: 'tools/call',
        params: { name: tool, arguments: args, tool_manifest_hash: manifestHash },
      };
      observations.toPage.push(message);
      if (!socket) throw new Error('the relay has no socket; the page has not connected');
      socket.write(encodeTextFrame(JSON.stringify(message)));
    },
    waitForPageMessage(predicate, timeoutMs = 30_000) {
      const existing = observations.fromPage.find(message =>
        predicate(message as Record<string, unknown>),
      );
      if (existing) return Promise.resolve(existing as Record<string, unknown>);
      return new Promise((resolve, reject) => {
        const timer = setTimeout(
          () => reject(new Error(`no matching message from the page inside ${timeoutMs} ms`)),
          timeoutMs,
        );
        waiters.push({
          predicate,
          resolve: message => {
            clearTimeout(timer);
            resolve(message);
          },
        });
      });
    },
    close() {
      socket?.end();
      return new Promise<void>(resolve => server.close(() => resolve()));
    },
  };
}

/** A per-connection nonce, as a browser `WebSocket` would generate. */
export function connectionNonce(): string {
  return randomBytes(16).toString('base64');
}

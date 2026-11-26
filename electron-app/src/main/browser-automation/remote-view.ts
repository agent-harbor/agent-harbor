/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The live remote view of an `ah browser` page that a person drives during a
 * handoff (`ah.requestHumanAttention`, BRW-AREQ2).
 *
 * This is the "Primary: CDP Screencast" design of
 * `specs/Browser-Automation/README.md` § "User Intervention — Remote Display":
 * the page's frames come from Chrome DevTools Protocol `Page.startScreencast`
 * (https://chromedevtools.github.io/devtools-protocol/tot/Page/#method-startScreencast)
 * through Electron's `webContents.debugger`
 * (https://www.electronjs.org/docs/latest/api/debugger), and the person's
 * clicks and keys go back through `Input.dispatchMouseEvent` and
 * `Input.dispatchKeyEvent` (a typed character as a key press carrying its
 * text, a shortcut with its modifiers), and pasted text through
 * `Input.insertText`
 * (https://chromedevtools.github.io/devtools-protocol/tot/Input/). The
 * control page leaves the paste shortcut to the viewer's browser and sends
 * the text of the resulting `paste` event
 * (https://w3c.github.io/clipboard-apis/#clipboard-event-paste). A small
 * control page with a `<canvas>` is served on loopback; it talks to this
 * process over a WebSocket (RFC 6455, https://www.rfc-editor.org/rfc/rfc6455),
 * implemented here directly so the host needs no extra dependency.
 *
 * When the debugger cannot be attached, or the screencast sends no frame (an
 * offscreen window on some platforms), frames fall back to Electron's own
 * capture (`paint` events of an offscreen window, `capturePage` otherwise)
 * and input to `webContents.sendInputEvent`.
 *
 * Access: the server binds 127.0.0.1 on an ephemeral port, every path carries
 * a 256-bit random token, every request must name this server in its `Host`
 * header (a DNS-rebinding defence:
 * https://developer.mozilla.org/en-US/docs/Web/Security/Attacks/DNS_rebinding),
 * the WebSocket refuses a foreign `Origin`, and the page is served with a
 * strict Content-Security-Policy.
 */

import { createHash, randomBytes, timingSafeEqual } from 'crypto';
import { createServer, IncomingMessage, Server, ServerResponse } from 'http';
import type { Socket } from 'net';
import type { NativeImage, WebContents } from 'electron';

/** What the person did in the view, reported to the CLI. */
export type RemoteViewEvent = 'attached' | 'input' | 'done' | 'declined';

/** A message from the control page. Coordinates are page CSS pixels. */
export type RemoteViewInput =
  | {
      type: 'mouse';
      action: 'down' | 'up' | 'move';
      x: number;
      y: number;
      button?: 'left' | 'middle' | 'right';
      clickCount?: number;
    }
  /**
   * Text for the focused field. With `key`, it is one character the person
   * typed, replayed as that key's press so the page sees its key events;
   * without, it is pasted text, inserted as it is.
   */
  | { type: 'text'; text: string; key?: string; code?: string; keyCode?: number }
  /** A key that types nothing (Enter, Tab, Backspace, arrows, a shortcut). */
  | {
      type: 'key';
      action: 'down' | 'up';
      key: string;
      code?: string;
      keyCode?: number;
      /** CDP's modifier bit field: Alt 1, Control 2, Meta 4, Shift 8. */
      modifiers?: number;
    }
  | { type: 'done' }
  | { type: 'decline' };

const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
/** Largest frame a client may send (input messages are tiny). */
const MAX_CLIENT_PAYLOAD = 64 * 1024;
/** Largest text one `text` message may insert, in UTF-16 code units. */
const MAX_TEXT_INPUT = 4096;
/**
 * The control page splits a paste into pieces of this many code points: a
 * code point is at most two UTF-16 units, so a piece never exceeds
 * `MAX_TEXT_INPUT`, and splitting by code point keeps surrogate pairs whole.
 */
const PASTE_CHUNK_CODE_POINTS = MAX_TEXT_INPUT / 2;
/** How long to wait for the first screencast frame before falling back. */
const SCREENCAST_FIRST_FRAME_MS = 1500;
/** Fallback capture interval. */
const FALLBACK_FRAME_MS = 250;

// ---------------------------------------------------------------------------
// WebSocket framing (RFC 6455 §5)
// ---------------------------------------------------------------------------

/** The `Sec-WebSocket-Accept` value for a client key (RFC 6455 §4.2.2). */
export function websocketAccept(key: string): string {
  return createHash('sha1')
    .update(key + WS_GUID)
    .digest('base64');
}

/** Encode one unmasked server frame (servers never mask, §5.1). */
export function encodeWebSocketFrame(payload: Buffer | string, opcode = 0x1): Buffer {
  const body = typeof payload === 'string' ? Buffer.from(payload, 'utf8') : payload;
  let header: Buffer;
  if (body.length < 126) {
    header = Buffer.from([0x80 | opcode, body.length]);
  } else if (body.length < 65536) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(body.length, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(body.length), 2);
  }
  return Buffer.concat([header, body]);
}

/** A complete frame decoded from a client. */
export interface DecodedFrame {
  opcode: number;
  payload: Buffer;
}

/**
 * Incremental decoder of client frames. Clients must mask (§5.1); an
 * unmasked, fragmented or oversized frame is a protocol error.
 */
export class WebSocketFrameDecoder {
  private buffer = Buffer.alloc(0);

  /** Feed bytes; returns the frames completed by them. Throws on a protocol error. */
  push(chunk: Buffer): DecodedFrame[] {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    const frames: DecodedFrame[] = [];
    for (;;) {
      if (this.buffer.length < 2) return frames;
      const first = this.buffer[0];
      const second = this.buffer[1];
      if ((first & 0x80) === 0) throw new Error('fragmented frames are not supported');
      if ((second & 0x80) === 0) throw new Error('client frames must be masked');
      let length = second & 0x7f;
      let offset = 2;
      if (length === 126) {
        if (this.buffer.length < 4) return frames;
        length = this.buffer.readUInt16BE(2);
        offset = 4;
      } else if (length === 127) {
        if (this.buffer.length < 10) return frames;
        const big = this.buffer.readBigUInt64BE(2);
        if (big > BigInt(MAX_CLIENT_PAYLOAD)) throw new Error('frame too large');
        length = Number(big);
        offset = 10;
      }
      if (length > MAX_CLIENT_PAYLOAD) throw new Error('frame too large');
      if (this.buffer.length < offset + 4 + length) return frames;
      const mask = this.buffer.subarray(offset, offset + 4);
      const payload = Buffer.from(this.buffer.subarray(offset + 4, offset + 4 + length));
      for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4];
      frames.push({ opcode: first & 0x0f, payload });
      this.buffer = this.buffer.subarray(offset + 4 + length);
    }
  }
}

// ---------------------------------------------------------------------------
// Input validation
// ---------------------------------------------------------------------------

/** Parse and validate one control-page message; `null` when invalid. */
export function parseRemoteViewInput(raw: string): RemoteViewInput | null {
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof value !== 'object' || value === null) return null;
  const msg = value as Record<string, unknown>;
  const finite = (n: unknown): n is number => typeof n === 'number' && Number.isFinite(n);
  switch (msg.type) {
    case 'done':
      return { type: 'done' };
    case 'decline':
      return { type: 'decline' };
    case 'mouse': {
      if (msg.action !== 'down' && msg.action !== 'up' && msg.action !== 'move') return null;
      if (!finite(msg.x) || !finite(msg.y)) return null;
      const button =
        msg.button === 'middle' || msg.button === 'right'
          ? (msg.button as 'middle' | 'right')
          : 'left';
      const clickCount = finite(msg.clickCount)
        ? Math.min(3, Math.max(1, Math.round(msg.clickCount)))
        : 1;
      return { type: 'mouse', action: msg.action, x: msg.x, y: msg.y, button, clickCount };
    }
    case 'text':
      if (
        typeof msg.text !== 'string' ||
        msg.text.length === 0 ||
        msg.text.length > MAX_TEXT_INPUT
      ) {
        return null;
      }
      if (msg.key === undefined) return { type: 'text', text: msg.text };
      // A typed character: one code point, named by its key.
      if (
        typeof msg.key !== 'string' ||
        msg.key.length === 0 ||
        msg.key.length > 32 ||
        Array.from(msg.text).length !== 1
      ) {
        return null;
      }
      return {
        type: 'text',
        text: msg.text,
        key: msg.key,
        code: typeof msg.code === 'string' ? msg.code.slice(0, 32) : undefined,
        keyCode: finite(msg.keyCode) ? Math.round(msg.keyCode) : undefined,
      };
    case 'key':
      if (msg.action !== 'down' && msg.action !== 'up') return null;
      if (typeof msg.key !== 'string' || msg.key.length === 0 || msg.key.length > 32) return null;
      return {
        type: 'key',
        action: msg.action,
        key: msg.key,
        code: typeof msg.code === 'string' ? msg.code.slice(0, 32) : undefined,
        keyCode: finite(msg.keyCode) ? Math.round(msg.keyCode) : undefined,
        modifiers: finite(msg.modifiers) ? Math.round(msg.modifiers) & 0xf : 0,
      };
    default:
      return null;
  }
}

/** Clamp a coordinate into the viewport. */
export function clampToViewport(
  x: number,
  y: number,
  viewport: { width: number; height: number },
): { x: number; y: number } {
  return {
    x: Math.min(Math.max(0, x), Math.max(0, viewport.width - 1)),
    y: Math.min(Math.max(0, y), Math.max(0, viewport.height - 1)),
  };
}

// ---------------------------------------------------------------------------
// The control page
// ---------------------------------------------------------------------------

function escapeHtml(text: string): string {
  return text.replace(/[&<>"']/g, ch => `&#${ch.charCodeAt(0)};`);
}

/** The control page: the live viewport in a canvas, plus Done and Decline. */
export function controlPageHtml(title: string, nonce: string): string {
  return `<!doctype html>
<html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>Agent Harbor handoff</title>
<style>
body{margin:0;font:14px system-ui,sans-serif;background:#111;color:#eee}
header{display:flex;gap:12px;align-items:center;padding:8px 12px;background:#222}
header h1{font-size:15px;margin:0;flex:1}
button{font:inherit;padding:6px 14px;border-radius:6px;border:0;cursor:pointer}
#done{background:#2e7d32;color:#fff}#decline{background:#555;color:#fff}
#status{padding:4px 12px;color:#aaa;min-height:1.2em}
canvas{display:block;max-width:100%;outline:none;margin:0 auto;background:#000;cursor:default}
</style></head>
<body>
<header><h1 id="title">${escapeHtml(title)}</h1>
<button id="done" type="button">Done</button><button id="decline" type="button">Decline</button></header>
<div id="status">Connecting…</div>
<canvas id="view" tabindex="0" width="1" height="1"></canvas>
<script nonce="${nonce}">
(() => {
  const canvas = document.getElementById('view');
  const ctx = canvas.getContext('2d');
  const status = document.getElementById('status');
  let viewport = { width: 1, height: 1 };
  // The socket is the page's own path plus /ws, never its query or
  // fragment. Served through the daemon (an opaque, sandboxed origin, whose
  // socket's Origin is null) the page carries a one-time ticket in a meta
  // tag the daemon added; the loopback view has none.
  const wsUrl = new URL(location.href);
  wsUrl.protocol = wsUrl.protocol === 'https:' ? 'wss:' : 'ws:';
  wsUrl.pathname = wsUrl.pathname.replace(/\\/?$/, '/ws');
  wsUrl.search = '';
  wsUrl.hash = '';
  const ticketMeta = document.querySelector('meta[name="ah-view-ticket"]');
  const ticket = ticketMeta ? ticketMeta.getAttribute('content') : null;
  if (ticket) wsUrl.search = '?ticket=' + encodeURIComponent(ticket);
  const ws = new WebSocket(wsUrl.toString());
  const send = msg => { if (ws.readyState === 1) ws.send(JSON.stringify(msg)); };
  ws.onopen = () => { status.textContent = 'Live. Click into the page to interact.'; };
  ws.onclose = () => { status.textContent = 'The handoff has ended.'; };
  ws.onmessage = event => {
    const msg = JSON.parse(event.data);
    if (msg.type === 'frame') {
      viewport = { width: msg.viewportWidth, height: msg.viewportHeight };
      const img = new Image();
      img.onload = () => {
        if (canvas.width !== img.width || canvas.height !== img.height) {
          canvas.width = img.width; canvas.height = img.height;
        }
        ctx.drawImage(img, 0, 0);
      };
      img.src = 'data:image/' + msg.format + ';base64,' + msg.data;
    } else if (msg.type === 'status') {
      status.textContent = msg.text;
    }
  };
  const point = e => {
    const r = canvas.getBoundingClientRect();
    return { x: (e.clientX - r.left) * viewport.width / r.width, y: (e.clientY - r.top) * viewport.height / r.height };
  };
  const button = e => (e.button === 1 ? 'middle' : e.button === 2 ? 'right' : 'left');
  canvas.addEventListener('mousedown', e => { canvas.focus(); send({ type: 'mouse', action: 'down', ...point(e), button: button(e), clickCount: e.detail || 1 }); e.preventDefault(); });
  canvas.addEventListener('mouseup', e => send({ type: 'mouse', action: 'up', ...point(e), button: button(e), clickCount: e.detail || 1 }));
  let lastMove = 0;
  canvas.addEventListener('mousemove', e => { const now = Date.now(); if (now - lastMove > 40) { lastMove = now; send({ type: 'mouse', action: 'move', ...point(e) }); } });
  canvas.addEventListener('contextmenu', e => e.preventDefault());
  // The paste shortcut is left to this browser: cancelling its key down
  // would cancel the paste itself, and the page gets the clipboard's text
  // from the paste listener below instead of a bare V.
  const pasteShortcut = e => ((e.ctrlKey || e.metaKey) && !e.altKey && (e.key === 'v' || e.key === 'V')) || (e.shiftKey && e.key === 'Insert');
  // A key that types one character. Option (macOS) and AltGr (Ctrl+Alt
  // elsewhere) compose characters, so they still type; Cmd and a plain Ctrl
  // make a shortcut.
  const typesCharacter = e => !e.isComposing && Array.from(e.key).length === 1 && !e.metaKey && (!e.ctrlKey || e.altKey);
  const modifiers = e => (e.altKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.metaKey ? 4 : 0) | (e.shiftKey ? 8 : 0);
  canvas.addEventListener('keydown', e => {
    if (pasteShortcut(e)) return;
    if (typesCharacter(e)) { send({ type: 'text', text: e.key, key: e.key, code: e.code, keyCode: e.keyCode }); }
    else { send({ type: 'key', action: 'down', key: e.key, code: e.code, keyCode: e.keyCode, modifiers: modifiers(e) }); }
    e.preventDefault();
  });
  canvas.addEventListener('keyup', e => { if (!pasteShortcut(e) && !typesCharacter(e)) send({ type: 'key', action: 'up', key: e.key, code: e.code, keyCode: e.keyCode, modifiers: modifiers(e) }); });
  // Pasted text goes to the page whole, in pieces the server accepts: at
  // most ${PASTE_CHUNK_CODE_POINTS} code points, so at most ${MAX_TEXT_INPUT} UTF-16 units each
  // and never a surrogate pair split between two pieces.
  document.addEventListener('paste', e => {
    const chars = Array.from(e.clipboardData ? e.clipboardData.getData('text/plain') : '');
    e.preventDefault();
    for (let i = 0; i < chars.length; i += ${PASTE_CHUNK_CODE_POINTS}) send({ type: 'text', text: chars.slice(i, i + ${PASTE_CHUNK_CODE_POINTS}).join('') });
  });
  document.getElementById('done').onclick = () => { send({ type: 'done' }); status.textContent = 'Handing the page back to the agent…'; };
  document.getElementById('decline').onclick = () => { send({ type: 'decline' }); status.textContent = 'Declined.'; };
})();
</script></body></html>`;
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

/** A frame for the control page. */
interface ViewFrame {
  format: 'jpeg' | 'png';
  data: string;
  viewportWidth: number;
  viewportHeight: number;
}

export interface RemoteViewOptions {
  webContents: WebContents;
  /** Shown at the top of the control page. */
  title: string;
  /** What the person did; `attached` and `input` are reported once each. */
  onEvent: (event: RemoteViewEvent) => void;
  /** Bind address; loopback unless a caller has a reason. */
  host?: string;
}

/**
 * One handoff's remote view: serves the control page and streams the live
 * page while at least one viewer is connected.
 */
/**
 * The ports of every remote view this process has listening. A browser the
 * daemon hosts for an agent session never reaches them
 * (`browser-automation/egress-proxy.ts`): a view is the person's channel.
 */
const listeningViewPorts = new Set<number>();

/** The ports of this process's listening remote views (see above). */
export function remoteViewPorts(): ReadonlySet<number> {
  return listeningViewPorts;
}

export class RemoteViewServer {
  private server: Server | null = null;
  private readonly token = randomBytes(32).toString('hex');
  private readonly nonce = randomBytes(16).toString('base64');
  private readonly clients = new Set<Socket>();
  private readonly host: string;
  private port = 0;
  private lastFrame: ViewFrame | null = null;
  private stopFrames: (() => void) | null = null;
  private cdpAttachedByUs = false;
  private cdpActive = false;
  private reported = new Set<RemoteViewEvent>();
  /**
   * Input is relayed one message at a time, in the order it arrived: a typed
   * character is two CDP commands, and a paste or a Backspace must not
   * overtake the characters typed before it.
   */
  private inputQueue: Promise<void> = Promise.resolve();
  private stopped = false;

  constructor(private readonly options: RemoteViewOptions) {
    this.host = options.host ?? '127.0.0.1';
  }

  /** Start listening; resolves to the control page's URL. */
  async start(): Promise<string> {
    const server = createServer((req, res) => this.handleHttp(req, res));
    server.on('upgrade', (req: IncomingMessage, socket: Socket) => this.handleUpgrade(req, socket));
    await new Promise<void>((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, this.host, () => resolve());
    });
    // A run that ended while the listener was still binding (the script
    // returned or timed out right after `ah.requestHumanAttention`) already
    // stopped this view; listening now would leave a server nobody stops,
    // serving the page to the token's holder after the run.
    if (this.stopped) {
      server.close();
      throw new Error('the remote view was stopped before it started');
    }
    const address = server.address();
    if (address === null || typeof address === 'string') {
      server.close();
      throw new Error('remote view server has no TCP address');
    }
    this.port = address.port;
    this.server = server;
    listeningViewPorts.add(this.port);
    return this.url();
  }

  url(): string {
    return `http://${this.host}:${this.port}/handoff/${this.token}`;
  }

  /** Stop streaming, close every viewer and the listener. Idempotent. */
  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.stopStreaming();
    for (const socket of this.clients) {
      try {
        socket.end(encodeWebSocketFrame(Buffer.alloc(0), 0x8));
      } catch {
        socket.destroy();
      }
    }
    this.clients.clear();
    this.server?.close();
    this.server = null;
    listeningViewPorts.delete(this.port);
  }

  private tokenMatches(candidate: string): boolean {
    const a = Buffer.from(candidate);
    const b = Buffer.from(this.token);
    return a.length === b.length && timingSafeEqual(a, b);
  }

  /** This server's `host:port`, as a request's `Host` header must name it. */
  private authority(): string {
    const host = this.host.includes(':') ? `[${this.host}]` : this.host;
    return `${host}:${this.port}`;
  }

  /**
   * Whether a request is addressed to this server by its own address. A page
   * of another site that re-resolves its own name to 127.0.0.1 (DNS
   * rebinding) sends its own name in `Host`; refusing it keeps such a page
   * out even if it ever learned a token.
   */
  private hostMatches(req: IncomingMessage): boolean {
    return (req.headers.host ?? '').toLowerCase() === this.authority();
  }

  /** `/handoff/<token>` → `''`, `/handoff/<token>/ws` → `'ws'`, else null. */
  private route(url: string | undefined): string | null {
    const path = (url ?? '').split('?')[0];
    const match = /^\/handoff\/([0-9a-f]+)(\/ws)?\/?$/.exec(path);
    if (!match || !this.tokenMatches(match[1])) return null;
    return match[2] ? 'ws' : '';
  }

  private handleHttp(req: IncomingMessage, res: ServerResponse): void {
    if (req.method !== 'GET' || !this.hostMatches(req) || this.route(req.url) !== '') {
      res.writeHead(404, { 'Content-Type': 'text/plain' }).end('not found');
      return;
    }
    const origin = `http://${this.authority()}`;
    res.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
      'Referrer-Policy': 'no-referrer',
      'X-Frame-Options': 'DENY',
      'Content-Security-Policy':
        `default-src 'none'; script-src 'nonce-${this.nonce}'; style-src 'unsafe-inline'; ` +
        `img-src data:; connect-src ws://${this.authority()} ${origin}; frame-ancestors 'none'`,
    });
    res.end(controlPageHtml(this.options.title, this.nonce));
  }

  private handleUpgrade(req: IncomingMessage, socket: Socket): void {
    const key = req.headers['sec-websocket-key'];
    const origin = req.headers.origin;
    const ownOrigin = `http://${this.authority()}`;
    if (
      this.stopped ||
      !this.hostMatches(req) ||
      this.route(req.url) !== 'ws' ||
      typeof key !== 'string' ||
      (req.headers.upgrade ?? '').toLowerCase() !== 'websocket' ||
      (origin !== undefined && origin !== ownOrigin)
    ) {
      socket.end('HTTP/1.1 403 Forbidden\r\n\r\n');
      return;
    }
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n' +
        `Sec-WebSocket-Accept: ${websocketAccept(key)}\r\n\r\n`,
    );
    socket.setNoDelay(true);
    this.clients.add(socket);
    this.report('attached');
    const decoder = new WebSocketFrameDecoder();
    socket.on('data', (chunk: Buffer) => {
      let frames: DecodedFrame[];
      try {
        frames = decoder.push(chunk);
      } catch {
        socket.destroy();
        return;
      }
      for (const frame of frames) {
        if (frame.opcode === 0x8) {
          socket.end(encodeWebSocketFrame(Buffer.alloc(0), 0x8));
          return;
        }
        if (frame.opcode === 0x9) {
          socket.write(encodeWebSocketFrame(frame.payload, 0xa));
          continue;
        }
        if (frame.opcode !== 0x1) continue;
        const input = parseRemoteViewInput(frame.payload.toString('utf8'));
        if (input !== null) {
          this.inputQueue = this.inputQueue.then(() =>
            this.handleInput(input).catch(() => undefined),
          );
        }
      }
    });
    const forget = (): void => {
      this.clients.delete(socket);
      if (this.clients.size === 0) this.stopStreaming();
    };
    socket.on('close', forget);
    socket.on('error', forget);
    if (this.lastFrame !== null) {
      socket.write(encodeWebSocketFrame(JSON.stringify({ type: 'frame', ...this.lastFrame })));
    }
    void this.startStreaming();
  }

  private report(event: RemoteViewEvent): void {
    if (event === 'attached' || event === 'input') {
      if (this.reported.has(event)) return;
      this.reported.add(event);
    }
    this.options.onEvent(event);
  }

  private broadcast(message: unknown): void {
    const frame = encodeWebSocketFrame(JSON.stringify(message));
    for (const socket of this.clients) {
      // A viewer that cannot keep up skips frames rather than buffering
      // the whole stream.
      if (socket.writableLength < 4 * 1024 * 1024) socket.write(frame);
    }
  }

  private publishFrame(frame: ViewFrame): void {
    this.lastFrame = frame;
    this.broadcast({ type: 'frame', ...frame });
  }

  private viewport(): { width: number; height: number } {
    const wc = this.options.webContents;
    const owner = (
      wc as unknown as { getOwnerBrowserWindow?: () => { getContentSize(): number[] } | null }
    ).getOwnerBrowserWindow?.();
    const size = owner?.getContentSize() ?? [1280, 900];
    return { width: size[0], height: size[1] };
  }

  private async startStreaming(): Promise<void> {
    if (this.stopFrames !== null || this.stopped) return;
    const wc = this.options.webContents;
    const stops: (() => void)[] = [];
    this.stopFrames = () => stops.splice(0).forEach(stop => stop());
    let gotScreencastFrame = false;
    try {
      const dbg = wc.debugger;
      if (!dbg.isAttached()) {
        dbg.attach('1.3');
        this.cdpAttachedByUs = true;
      }
      const onMessage = (
        _event: unknown,
        method: string,
        params: Record<string, unknown>,
      ): void => {
        if (method !== 'Page.screencastFrame') return;
        gotScreencastFrame = true;
        const metadata = (params.metadata ?? {}) as { deviceWidth?: number; deviceHeight?: number };
        const fallback = this.viewport();
        this.publishFrame({
          format: 'jpeg',
          data: String(params.data ?? ''),
          viewportWidth: metadata.deviceWidth ?? fallback.width,
          viewportHeight: metadata.deviceHeight ?? fallback.height,
        });
        void dbg
          .sendCommand('Page.screencastFrameAck', { sessionId: params.sessionId })
          .catch(() => undefined);
      };
      dbg.on('message', onMessage);
      stops.push(() => {
        dbg.removeListener('message', onMessage);
        void dbg.sendCommand('Page.stopScreencast').catch(() => undefined);
      });
      await dbg.sendCommand('Page.startScreencast', {
        format: 'jpeg',
        quality: 70,
        everyNthFrame: 1,
      });
      this.cdpActive = true;
    } catch {
      this.cdpActive = false;
    }
    // Without a screencast frame soon, capture through Electron instead.
    const fallbackTimer = setTimeout(
      () => {
        if (gotScreencastFrame || this.stopFrames === null) return;
        stops.push(this.startFallbackFrames());
      },
      this.cdpActive ? SCREENCAST_FIRST_FRAME_MS : 0,
    );
    stops.push(() => clearTimeout(fallbackTimer));
  }

  private startFallbackFrames(): () => void {
    const wc = this.options.webContents;
    let latest: NativeImage | null = null;
    const offscreen = wc.isOffscreen();
    const onPaint = (_e: unknown, _dirty: unknown, image: NativeImage): void => {
      latest = image;
    };
    if (offscreen) {
      wc.on('paint', onPaint);
      if (!wc.isPainting()) wc.startPainting();
    }
    const timer = setInterval(() => {
      void (async () => {
        if (wc.isDestroyed()) return;
        let image: NativeImage | null;
        if (offscreen) {
          wc.invalidate();
          image = latest;
        } else {
          image = await wc.capturePage().catch(() => null);
        }
        if (image === null || image.isEmpty()) return;
        const { width, height } = this.viewport();
        this.publishFrame({
          format: 'jpeg',
          data: image.toJPEG(70).toString('base64'),
          viewportWidth: width,
          viewportHeight: height,
        });
      })();
    }, FALLBACK_FRAME_MS);
    return () => {
      clearInterval(timer);
      if (offscreen) wc.removeListener('paint', onPaint);
    };
  }

  private stopStreaming(): void {
    this.stopFrames?.();
    this.stopFrames = null;
    this.cdpActive = false;
    const wc = this.options.webContents;
    if (this.cdpAttachedByUs && !wc.isDestroyed()) {
      try {
        wc.debugger.detach();
      } catch {
        // already detached
      }
    }
    this.cdpAttachedByUs = false;
  }

  /** Relay one control-page message to the page (or report Done/Decline). */
  private async handleInput(input: RemoteViewInput): Promise<void> {
    if (input.type === 'done') {
      this.broadcast({ type: 'status', text: 'Handing the page back to the agent…' });
      this.report('done');
      return;
    }
    if (input.type === 'decline') {
      this.broadcast({ type: 'status', text: 'Declined.' });
      this.report('declined');
      return;
    }
    const wc = this.options.webContents;
    if (wc.isDestroyed()) return;
    this.report('input');
    const dbg = wc.debugger;
    const cdp = this.cdpActive && dbg.isAttached();
    if (input.type === 'mouse') {
      const { x, y } = clampToViewport(input.x, input.y, this.viewport());
      if (cdp) {
        const type =
          input.action === 'down'
            ? 'mousePressed'
            : input.action === 'up'
              ? 'mouseReleased'
              : 'mouseMoved';
        await dbg.sendCommand('Input.dispatchMouseEvent', {
          type,
          x,
          y,
          button: input.action === 'move' ? 'none' : (input.button ?? 'left'),
          clickCount: input.action === 'move' ? 0 : (input.clickCount ?? 1),
        });
      } else {
        const type =
          input.action === 'down' ? 'mouseDown' : input.action === 'up' ? 'mouseUp' : 'mouseMove';
        wc.sendInputEvent({
          type,
          x: Math.round(x),
          y: Math.round(y),
          button: input.button ?? 'left',
          clickCount: input.clickCount ?? 1,
        });
      }
      return;
    }
    if (input.type === 'text') {
      if (cdp && input.key !== undefined) {
        // A typed character is replayed as its key's press, carrying the
        // text, as a person's typing reaches the page: keydown, keypress,
        // beforeinput, input, keyup. Pages that watch keys (a submit button
        // enabled on keyup, a caps-lock hint) then see the typing.
        const key = { key: input.key, code: input.code, windowsVirtualKeyCode: input.keyCode };
        await dbg.sendCommand('Input.dispatchKeyEvent', {
          type: 'keyDown',
          text: input.text,
          unmodifiedText: input.text,
          ...key,
        });
        await dbg.sendCommand('Input.dispatchKeyEvent', { type: 'keyUp', ...key });
      } else if (cdp) {
        await dbg.sendCommand('Input.insertText', { text: input.text });
      } else {
        await wc.insertText(input.text);
      }
      return;
    }
    // input.type === 'key'
    if (cdp) {
      // Enter must carry its text, or it submits nothing (CDP sends no
      // `char` for a raw key down).
      const enter = input.key === 'Enter';
      await dbg.sendCommand('Input.dispatchKeyEvent', {
        type: input.action === 'down' ? (enter ? 'keyDown' : 'rawKeyDown') : 'keyUp',
        text: input.action === 'down' && enter ? '\r' : undefined,
        key: input.key,
        code: input.code,
        windowsVirtualKeyCode: input.keyCode,
        modifiers: input.modifiers ?? 0,
      });
    } else {
      const bits = input.modifiers ?? 0;
      const modifiers: ('alt' | 'control' | 'meta' | 'shift')[] = [];
      if (bits & 1) modifiers.push('alt');
      if (bits & 2) modifiers.push('control');
      if (bits & 4) modifiers.push('meta');
      if (bits & 8) modifiers.push('shift');
      wc.sendInputEvent({
        type: input.action === 'down' ? 'keyDown' : 'keyUp',
        keyCode: input.key,
        modifiers,
      });
    }
  }
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the handoff remote view (`browser-automation/remote-view.ts`,
 * BRW-AREQ2): WebSocket framing, the control-page input protocol, and the
 * server's access checks and CDP relay against a recording stand-in for
 * Electron's `webContents` (the real host is exercised end to end by
 * `crates/ah-cli/tests/browser_handoff.rs`).
 */

import { test, expect } from '@playwright/test';
import { request as httpRequest } from 'http';
import { connect, type Socket } from 'net';
import { randomBytes } from 'crypto';
import { EventEmitter } from 'events';
import { runInNewContext } from 'vm';
import type { WebContents } from 'electron';
import {
  RemoteViewServer,
  remoteViewPorts,
  WebSocketFrameDecoder,
  clampToViewport,
  controlPageHtml,
  encodeWebSocketFrame,
  parseRemoteViewInput,
  websocketAccept,
  type RemoteViewEvent,
} from '../browser-automation/remote-view';

/** A masked client frame (RFC 6455 §5.3). */
function clientFrame(text: string, opcode = 0x1): Buffer {
  const payload = Buffer.from(text, 'utf8');
  const mask = randomBytes(4);
  const masked = Buffer.from(payload.map((byte, i) => byte ^ mask[i % 4]));
  let header: Buffer;
  if (payload.length < 126) {
    header = Buffer.from([0x80 | opcode, 0x80 | payload.length]);
  } else {
    header = Buffer.alloc(4);
    header[0] = 0x80 | opcode;
    header[1] = 0x80 | 126;
    header.writeUInt16BE(payload.length, 2);
  }
  return Buffer.concat([header, mask, masked]);
}

/** Decode unmasked server frames. */
function serverFrames(buffer: Buffer): { opcode: number; text: string }[] {
  const out: { opcode: number; text: string }[] = [];
  let offset = 0;
  while (offset + 2 <= buffer.length) {
    let length = buffer[offset + 1] & 0x7f;
    let start = offset + 2;
    if (length === 126) {
      length = buffer.readUInt16BE(offset + 2);
      start = offset + 4;
    } else if (length === 127) {
      length = Number(buffer.readBigUInt64BE(offset + 2));
      start = offset + 10;
    }
    if (start + length > buffer.length) break;
    out.push({
      opcode: buffer[offset] & 0x0f,
      text: buffer.subarray(start, start + length).toString(),
    });
    offset = start + length;
  }
  return out;
}

test.describe('WebSocket framing', () => {
  test('accept key matches RFC 6455 §1.3', () => {
    expect(websocketAccept('dGhlIHNhbXBsZSBub25jZQ==')).toBe('s3pPLMBiTxaQ9kYGzzhZRbK+xOo=');
  });

  test('server frames use the right length encodings', () => {
    expect(encodeWebSocketFrame('hi')).toEqual(Buffer.from([0x81, 2, 0x68, 0x69]));
    const medium = encodeWebSocketFrame(Buffer.alloc(300));
    expect(medium[1]).toBe(126);
    expect(medium.readUInt16BE(2)).toBe(300);
    const large = encodeWebSocketFrame(Buffer.alloc(70000));
    expect(large[1]).toBe(127);
    expect(Number(large.readBigUInt64BE(2))).toBe(70000);
  });

  test('decoder unmasks, handles split input, and refuses unmasked or oversized frames', () => {
    const decoder = new WebSocketFrameDecoder();
    const frame = clientFrame('{"type":"done"}');
    expect(decoder.push(frame.subarray(0, 3))).toEqual([]);
    const frames = decoder.push(frame.subarray(3));
    expect(frames).toHaveLength(1);
    expect(frames[0].payload.toString()).toBe('{"type":"done"}');
    expect(() => new WebSocketFrameDecoder().push(encodeWebSocketFrame('x'))).toThrow(/masked/);
    const huge = Buffer.alloc(10);
    huge[0] = 0x81;
    huge[1] = 0x80 | 127;
    huge.writeBigUInt64BE(BigInt(10 * 1024 * 1024), 2);
    expect(() => new WebSocketFrameDecoder().push(huge)).toThrow(/too large/);
    const fragment = clientFrame('x');
    fragment[0] = 0x01;
    expect(() => new WebSocketFrameDecoder().push(fragment)).toThrow(/fragmented/);
  });
});

test.describe('control-page input', () => {
  test('accepts the protocol and rejects everything else', () => {
    expect(parseRemoteViewInput('{"type":"done"}')).toEqual({ type: 'done' });
    expect(parseRemoteViewInput('{"type":"decline"}')).toEqual({ type: 'decline' });
    expect(parseRemoteViewInput('{"type":"mouse","action":"down","x":10,"y":20}')).toEqual({
      type: 'mouse',
      action: 'down',
      x: 10,
      y: 20,
      button: 'left',
      clickCount: 1,
    });
    expect(parseRemoteViewInput('{"type":"text","text":"user@example.test"}')).toEqual({
      type: 'text',
      text: 'user@example.test',
    });
    // A typed character names its key; a key carries its modifiers.
    expect(
      parseRemoteViewInput('{"type":"text","text":"@","key":"@","code":"KeyL","keyCode":76}'),
    ).toEqual({ type: 'text', text: '@', key: '@', code: 'KeyL', keyCode: 76 });
    expect(
      parseRemoteViewInput('{"type":"key","action":"down","key":"Tab","modifiers":8}'),
    ).toEqual({
      type: 'key',
      action: 'down',
      key: 'Tab',
      code: undefined,
      keyCode: undefined,
      modifiers: 8,
    });
    for (const bad of [
      '{"type":"text","text":"ab","key":"a"}',
      '{"type":"text","text":"a","key":""}',
      'not json',
      'null',
      '{"type":"eval","code":"1"}',
      '{"type":"mouse","action":"drag","x":1,"y":1}',
      '{"type":"mouse","action":"down","x":"1","y":1}',
      '{"type":"mouse","action":"down","x":1e999,"y":1}',
      '{"type":"text","text":""}',
      JSON.stringify({ type: 'text', text: 'x'.repeat(5000) }),
      '{"type":"key","action":"down","key":""}',
    ]) {
      expect(parseRemoteViewInput(bad), bad).toBeNull();
    }
  });

  test('coordinates are clamped into the viewport', () => {
    expect(clampToViewport(-5, 9999, { width: 800, height: 600 })).toEqual({ x: 0, y: 599 });
  });

  test('the page escapes the title and carries the nonce', () => {
    const html = controlPageHtml('<img src=x onerror=alert(1)>', 'n0nce');
    expect(html).not.toContain('<img src=x');
    expect(html).toContain('&#60;img');
    expect(html).toContain('nonce="n0nce"');
  });

  /**
   * Run the control page's script against stand-ins for the DOM it touches
   * and answer the URL its WebSocket opens. Only `location`, `document`,
   * `WebSocket` and `Image` exist: a script that needed same-origin state
   * (cookies, `localStorage`), which the daemon's sandboxed, opaque-origin
   * copy of the page does not have, would throw here.
   */
  function socketUrlOf(pageUrl: string, ticket: string | null): string {
    const html = controlPageHtml('t', 'n');
    const script = /<script nonce="n">([\s\S]*?)<\/script>/.exec(html)?.[1];
    if (script === undefined) throw new Error('the page has no script');
    const element = (): Record<string, unknown> => ({
      addEventListener: () => undefined,
      getContext: () => ({ drawImage: () => undefined }),
      getBoundingClientRect: () => ({ left: 0, top: 0, width: 1, height: 1 }),
      focus: () => undefined,
      textContent: '',
    });
    const opened: string[] = [];
    class FakeSocket {
      readyState = 0;
      constructor(url: string) {
        opened.push(url);
      }
      send(): void {}
    }
    runInNewContext(script, {
      location: new URL(pageUrl),
      URL,
      WebSocket: FakeSocket,
      Image: function Image(this: Record<string, unknown>) {
        this.src = '';
      },
      JSON,
      Date,
      document: {
        addEventListener: () => undefined,
        getElementById: element,
        querySelector: (selector: string) =>
          selector === 'meta[name="ah-view-ticket"]' && ticket !== null
            ? { getAttribute: (name: string) => (name === 'content' ? ticket : null) }
            : null,
      },
    });
    expect(opened).toHaveLength(1);
    return opened[0]!;
  }

  test('the socket is the page path plus /ws, with the ticket the daemon gave it', () => {
    // The loopback view: no ticket, the token path.
    expect(socketUrlOf('http://127.0.0.1:5555/handoff/abc', null)).toBe(
      'ws://127.0.0.1:5555/handoff/abc/ws',
    );
    expect(socketUrlOf('http://127.0.0.1:5555/handoff/abc/', null)).toBe(
      'ws://127.0.0.1:5555/handoff/abc/ws',
    );
    // Through the daemon: its query and fragment never reach the socket,
    // the ticket does, encoded.
    expect(
      socketUrlOf('https://ah.example.lan/api/v1/notifications/n1/remote-view?x=1#f', 'a b/+'),
    ).toBe('wss://ah.example.lan/api/v1/notifications/n1/remote-view/ws?ticket=a%20b%2F%2B');
    expect(socketUrlOf('http://127.0.0.1:8080/api/v1/notifications/n1/remote-view', 'T')).toBe(
      'ws://127.0.0.1:8080/api/v1/notifications/n1/remote-view/ws?ticket=T',
    );
  });
});

/** A stand-in for the parts of `webContents` the view uses, recording CDP. */
class FakeWebContents extends EventEmitter {
  commands: { method: string; params: unknown }[] = [];
  attached = false;
  readonly debugger = Object.assign(new EventEmitter(), {
    isAttached: () => this.attached,
    attach: () => {
      this.attached = true;
    },
    detach: () => {
      this.attached = false;
    },
    sendCommand: async (method: string, params?: unknown) => {
      this.commands.push({ method, params });
      if (method === 'Page.startScreencast') {
        setTimeout(
          () =>
            this.debugger.emit('message', {}, 'Page.screencastFrame', {
              data: Buffer.from('jpeg-bytes').toString('base64'),
              metadata: { deviceWidth: 800, deviceHeight: 600 },
              sessionId: 1,
            }),
          10,
        );
      }
      return {};
    },
  });
  isDestroyed(): boolean {
    return false;
  }
  isOffscreen(): boolean {
    return true;
  }
  getOwnerBrowserWindow(): { getContentSize(): number[] } {
    return { getContentSize: () => [800, 600] };
  }
}

function get(url: string, headers: Record<string, string> = {}): Promise<number> {
  return new Promise((resolve, reject) => {
    httpRequest(url, { headers }, res => {
      res.resume();
      resolve(res.statusCode ?? 0);
    })
      .on('error', reject)
      .end();
  });
}

/** Open a raw WebSocket; resolves with the socket and the handshake status line. */
function openSocket(
  url: string,
  origin?: string,
  hostHeader?: string,
): Promise<{ socket: Socket; status: string; rest: Buffer }> {
  const parsed = new URL(url);
  return new Promise((resolve, reject) => {
    const socket = connect(Number(parsed.port), parsed.hostname, () => {
      socket.write(
        `GET ${parsed.pathname} HTTP/1.1\r\nHost: ${hostHeader ?? parsed.host}\r\nUpgrade: websocket\r\n` +
          `Connection: Upgrade\r\nSec-WebSocket-Key: ${randomBytes(16).toString('base64')}\r\n` +
          `Sec-WebSocket-Version: 13\r\n${origin ? `Origin: ${origin}\r\n` : ''}\r\n`,
      );
    });
    let buffer = Buffer.alloc(0);
    const onData = (chunk: Buffer): void => {
      buffer = Buffer.concat([buffer, chunk]);
      const end = buffer.indexOf('\r\n\r\n');
      if (end >= 0) {
        socket.removeListener('data', onData);
        resolve({
          socket,
          status: buffer.subarray(0, end).toString().split('\r\n')[0],
          rest: buffer.subarray(end + 4),
        });
      }
    };
    socket.on('data', onData);
    socket.on('error', reject);
    socket.on('end', () =>
      resolve({ socket, status: buffer.toString().split('\r\n')[0], rest: Buffer.alloc(0) }),
    );
  });
}

test.describe('RemoteViewServer', () => {
  test('serves only its token, refuses a foreign origin, streams frames and relays input', async () => {
    const wc = new FakeWebContents();
    const events: RemoteViewEvent[] = [];
    const view = new RemoteViewServer({
      webContents: wc as unknown as WebContents,
      title: 'Solve it',
      onEvent: event => events.push(event),
    });
    const url = await view.start();
    const viewPort = Number(new URL(url).port);
    try {
      // A listening view's port is known to the egress proxy, which never
      // lets a daemon-hosted page reach it.
      expect(remoteViewPorts().has(viewPort)).toBe(true);
      expect(url).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/handoff\/[0-9a-f]{64}$/);
      expect(await get(url)).toBe(200);
      expect(await get(url.replace(/[0-9a-f]{64}$/, 'f'.repeat(64)))).toBe(404);

      const foreign = await openSocket(`${url}/ws`, 'http://evil.example');
      expect(foreign.status).toContain('403');
      foreign.socket.destroy();

      // DNS rebinding: a page of another site whose name now resolves to
      // 127.0.0.1 reaches this port with its own name in `Host`. Even with
      // the token (and with no Origin, as a non-browser client) it is refused.
      const port = new URL(url).port;
      expect(await get(url, { Host: `rebind.example:${port}` })).toBe(404);
      const rebound = await openSocket(`${url}/ws`, undefined, `rebind.example:${port}`);
      expect(rebound.status).toContain('403');
      rebound.socket.destroy();
      const rebound2 = await openSocket(
        `${url}/ws`,
        `http://rebind.example:${port}`,
        `rebind.example:${port}`,
      );
      expect(rebound2.status).toContain('403');
      rebound2.socket.destroy();
      expect(events).toEqual([]);

      const { socket, status, rest } = await openSocket(`${url}/ws`, new URL(url).origin);
      expect(status).toContain('101');
      let received = rest;
      socket.on('data', (chunk: Buffer) => {
        received = Buffer.concat([received, chunk]);
      });
      await expect
        .poll(() => serverFrames(received).some(f => f.text.includes('"type":"frame"')), {
          timeout: 5000,
        })
        .toBe(true);
      const frame = JSON.parse(serverFrames(received).find(f => f.text.includes('"frame"'))!.text);
      expect(frame).toMatchObject({ format: 'jpeg', viewportWidth: 800, viewportHeight: 600 });
      expect(wc.commands.map(c => c.method)).toContain('Page.startScreencast');
      expect(wc.commands.map(c => c.method)).toContain('Page.screencastFrameAck');

      socket.write(clientFrame('{"type":"mouse","action":"down","x":5000,"y":10}'));
      socket.write(clientFrame('{"type":"text","text":"secret"}'));
      socket.write(clientFrame('{"type":"bogus"}'));
      socket.write(clientFrame('{"type":"done"}'));
      await expect.poll(() => events.includes('done'), { timeout: 5000 }).toBe(true);
      expect(events).toEqual(['attached', 'input', 'done']);
      const mouse = wc.commands.find(c => c.method === 'Input.dispatchMouseEvent');
      expect(mouse?.params).toMatchObject({ type: 'mousePressed', x: 799, y: 10, button: 'left' });
      expect(wc.commands.find(c => c.method === 'Input.insertText')?.params).toEqual({
        text: 'secret',
      });
      socket.destroy();
    } finally {
      view.stop();
    }
    // Stopped: the listener is gone.
    expect(remoteViewPorts().has(viewPort)).toBe(false);
    await expect(get(url)).rejects.toThrow();
    expect(wc.attached).toBe(false);
  });

  // The run that asked for the view can end while the listener is still
  // binding (a script that returns, throws or times out right after an
  // unawaited `ah.requestHumanAttention`); its cleanup stops the view then.
  // The view must not start listening afterwards: nothing would stop it, and
  // it would keep serving the page after the run.
  test('a view stopped while it is still binding never listens', async () => {
    const view = new RemoteViewServer({
      webContents: new FakeWebContents() as unknown as WebContents,
      title: 'Solve it',
      onEvent: () => undefined,
    });
    const starting = view.start();
    view.stop();
    const outcome = await starting.then(
      url => url,
      (error: unknown) => error,
    );
    if (typeof outcome === 'string') {
      const status = await get(outcome).catch(() => 0);
      throw new Error(`the stopped view listens at ${outcome} (GET answered ${status})`);
    }
    expect(outcome).toBeInstanceOf(Error);
    expect((outcome as Error).message).toContain('stopped before it started');
  });
});

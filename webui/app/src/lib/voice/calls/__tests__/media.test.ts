/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An answered call's media (lib/voice/calls/media.ts; WCALL-AREQ4 and
 * API.md's media socket): frames up, audio down, mute, and one end however
 * the media stops.
 *
 * Mocks, and why: the WebSocket, the microphone and the audio output are
 * fakes whose calls the test reads. A real microphone must never open and no
 * audio may play in an automated run (the voice drivers' rules), and jsdom
 * has none of them. The hub's side of the socket is its own test
 * (crates/ah-rest-server/tests/voice_engine_bridge.rs); the PCM conversion
 * is pcm-stream.test.ts's.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import { CALL_FRAME_BYTES } from '../../pcm-stream';
import { mediaSocketUrl, startCallMedia, type CallMediaDeps, type CallMediaSocket } from '../media';

class FakeSocket implements CallMediaSocket {
  binaryType = 'blob';
  readyState = 0;
  sent: unknown[] = [];
  closed = 0;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  constructor(readonly url: string) {}
  send(data: unknown) {
    this.sent.push(data);
  }
  close() {
    if (this.readyState === 3) return;
    this.closed += 1;
    this.readyState = 3;
    this.onclose?.(new Event('close') as CloseEvent);
  }
  open() {
    this.readyState = 1;
    this.onopen?.(new Event('open'));
  }
  receive(data: unknown) {
    this.onmessage?.(new MessageEvent('message', { data }));
  }
  dropFromServer() {
    this.readyState = 3;
    this.onclose?.(new Event('close') as CloseEvent);
  }
}

function harness(options: { microphoneFails?: boolean; microphone?: MediaStream } = {}) {
  let socket: FakeSocket | undefined;
  let feed: ((samples: Float32Array, rate: number) => void) | undefined;
  const captureStop = vi.fn();
  const player = { enqueue: vi.fn(), stop: vi.fn(), close: vi.fn() };
  const startCapture = vi.fn(async (onSamples: (s: Float32Array, r: number) => void) => {
    if (options.microphoneFails) throw new Error('NotAllowedError');
    feed = onSamples;
    return { stop: captureStop };
  });
  const deps: CallMediaDeps = {
    openSocket: url => (socket = new FakeSocket(url)),
    startCapture,
    createPlayer: () => player,
  };
  const onClosed = vi.fn();
  let dispose = () => {};
  const media = createRoot(d => {
    dispose = d;
    return startCallMedia(deps, {
      url: 'wss://hub.test/media',
      onClosed,
      ...(options.microphone ? { microphone: options.microphone } : {}),
    });
  });
  return {
    media,
    socket: () => socket!,
    feed: (samples: Float32Array, rate = 16_000) => feed?.(samples, rate),
    startCapture,
    captureStop,
    player,
    onClosed,
    dispose,
  };
}

/** Lets the capture's promise settle. */
const settle = () => new Promise(resolve => setTimeout(resolve, 0));

describe('startCallMedia', () => {
  it('opens the microphone only once the socket is open', async () => {
    const h = harness();
    expect(h.socket().binaryType).toBe('arraybuffer');
    expect(h.startCapture).not.toHaveBeenCalled();
    expect(h.media.microphone()).toBe('starting');
    h.socket().open();
    await settle();
    expect(h.startCapture).toHaveBeenCalledTimes(1);
    expect(h.media.microphone()).toBe('live');
    h.dispose();
  });

  it('captures from the microphone the answer opened, not a new one', async () => {
    const microphone = { getTracks: () => [] } as unknown as MediaStream;
    const h = harness({ microphone });
    h.socket().open();
    await settle();
    expect(h.startCapture).toHaveBeenCalledWith(expect.any(Function), microphone);
    h.dispose();
  });

  it('sends the microphone as 20 ms frames of 16 kHz PCM16, and plays what comes down', async () => {
    const h = harness();
    h.socket().open();
    await settle();
    h.feed(new Float32Array((16_000 / 50) * 3).fill(0.25));
    expect(h.socket().sent).toHaveLength(3);
    for (const frame of h.socket().sent) {
      expect((frame as Uint8Array).byteLength).toBe(CALL_FRAME_BYTES);
    }
    expect(h.media.framesSent()).toBe(3);
    const audio = new ArrayBuffer(960);
    h.socket().receive(audio);
    h.socket().receive('{"type":"ping"}');
    expect(h.player.enqueue).toHaveBeenCalledTimes(1);
    expect(h.player.enqueue).toHaveBeenCalledWith(audio);
    h.dispose();
  });

  it('muting stops the frames and keeps the microphone open; unmuting resumes them', async () => {
    const h = harness();
    h.socket().open();
    await settle();
    h.media.mute();
    expect(h.media.microphone()).toBe('muted');
    h.feed(new Float32Array(320 * 2));
    expect(h.socket().sent).toHaveLength(0);
    expect(h.captureStop).not.toHaveBeenCalled();
    h.media.unmute();
    expect(h.media.microphone()).toBe('live');
    h.feed(new Float32Array(320));
    expect(h.socket().sent).toHaveLength(1);
    h.dispose();
  });

  it('ends once when the hub closes the socket, releasing the microphone and the player', async () => {
    const h = harness();
    h.socket().open();
    await settle();
    h.socket().dropFromServer();
    h.media.close();
    expect(h.onClosed).toHaveBeenCalledTimes(1);
    expect(h.onClosed).toHaveBeenCalledWith('closed');
    expect(h.captureStop).toHaveBeenCalledTimes(1);
    expect(h.player.close).toHaveBeenCalledTimes(1);
    expect(h.media.microphone()).toBe('unavailable');
    h.feed(new Float32Array(320));
    expect(h.socket().sent).toHaveLength(0);
    h.dispose();
  });

  it('closing from here closes the socket and ends once', async () => {
    const h = harness();
    h.socket().open();
    await settle();
    h.media.close();
    h.media.close();
    expect(h.socket().closed).toBe(1);
    expect(h.onClosed).toHaveBeenCalledTimes(1);
    expect(h.captureStop).toHaveBeenCalledTimes(1);
    h.dispose();
  });

  it('a microphone that fails to open ends the media and closes the socket', async () => {
    const h = harness({ microphoneFails: true });
    h.socket().open();
    await settle();
    expect(h.media.microphone()).toBe('unavailable');
    expect(h.onClosed).toHaveBeenCalledWith('microphone_failed');
    expect(h.socket().closed).toBe(1);
    h.dispose();
  });

  it('a capture that opens after the media ended is stopped at once', async () => {
    const h = harness();
    h.socket().open();
    h.media.close();
    await settle();
    expect(h.captureStop).toHaveBeenCalledTimes(1);
    expect(h.media.microphone()).toBe('unavailable');
    h.dispose();
  });
});

describe('mediaSocketUrl', () => {
  it('turns the REST URL into ws(s) against the page', () => {
    expect(
      mediaSocketUrl('/api/v1/voice/calls/c/media?surface=s', { href: 'https://hub.test/tasks/1' }),
    ).toBe('wss://hub.test/api/v1/voice/calls/c/media?surface=s');
    expect(
      mediaSocketUrl('http://127.0.0.1:8080/api/v1/voice/calls/c/media?surface=s', {
        href: 'http://127.0.0.1:3000/',
      }),
    ).toBe('ws://127.0.0.1:8080/api/v1/voice/calls/c/media?surface=s');
  });
});

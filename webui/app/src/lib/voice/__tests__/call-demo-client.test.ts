/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VUC-D1.6: the staged call's page client. What it must guarantee
 * (Voice-Channel.md, WebUI And Desktop Voice Surfaces): nothing is captured
 * while the call rings, nor when it is declined, deferred or answered with
 * "text me"; the microphone opens on Answer only, and every track stops when
 * the call ends, whatever ends it.
 *
 * Doubles, and why: the WebSocket is a scripted fake (the server's protocol
 * is tested against the real server in PoC/voice-mode/conductor/tests/
 * test_call_server.py); the microphone is a recording stand-in for
 * startBrowserVoiceCapture, since jsdom has no getUserMedia and no test may
 * open a microphone; the player records what it would play.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createCallDemoClient, type CallDemoSocket } from '../call-demo-client';

class FakeSocket implements CallDemoSocket {
  sent: (string | ArrayBuffer | Uint8Array)[] = [];
  readyState = 1;
  binaryType = 'arraybuffer';
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  send(data: string | ArrayBuffer | Uint8Array) {
    this.sent.push(data);
  }
  close() {
    this.readyState = 3;
    this.onclose?.();
  }
  json(message: unknown) {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
  bytes(data: ArrayBuffer) {
    this.onmessage?.({ data });
  }
  sentJson() {
    return this.sent.filter(m => typeof m === 'string').map(m => JSON.parse(m as string));
  }
}

function setup() {
  const socket = new FakeSocket();
  const stopCapture = vi.fn(async () => null);
  let onSamples: ((s: Float32Array, rate: number) => void) | undefined;
  const startCapture = vi.fn(
    async (options: { onSamples?: (s: Float32Array, rate: number) => void }) => {
      onSamples = options.onSamples;
      return { stop: stopCapture };
    },
  );
  const played: ArrayBuffer[] = [];
  const stopPlayer = vi.fn();
  const ringer = { start: vi.fn(), stop: vi.fn() };
  const events: { type: string }[] = [];
  const client = createCallDemoClient(
    { url: 'ws://localhost/call-demo/ws', onEvent: e => events.push(e) },
    {
      openSocket: () => socket,
      startCapture,
      createPlayer: () => ({
        enqueue: (b: ArrayBuffer) => played.push(b),
        stop: stopPlayer,
        close: vi.fn(),
        stats: () => ({
          underruns: 2,
          underrun_secs: 0.3,
          context_rate: 24_000,
          base_latency: 0.005,
          output_latency: 0.02,
          lead_secs: 0.16,
        }),
        bufferedSecs: () => 0.1,
      }),
      createRinger: () => ringer,
    },
  );
  socket.onopen?.();
  socket.json({ type: 'hello', kinds: ['urgent', 'call_request'] });
  const ring = (kind = 'urgent') =>
    socket.json({
      type: 'ring',
      call_id: 'call-1',
      kind,
      talker: 'minicpm',
      title: 'T',
      situation: 'S',
      questions: [],
      brief: '# B',
    });
  return {
    socket,
    client,
    startCapture,
    stopCapture,
    played,
    stopPlayer,
    ringer,
    events,
    ring,
    samples: (s: Float32Array, rate: number) => onSamples?.(s, rate),
  };
}

describe('createCallDemoClient', () => {
  it('stages a call with its kind, delay and talker', () => {
    const t = setup();
    t.client.stage({ kind: 'call_request', delaySeconds: 10, talker: 'cascade' });
    expect(t.socket.sentJson()).toContainEqual({
      type: 'stage',
      kind: 'call_request',
      delay_s: 10,
      talker: 'cascade',
    });
  });

  it('stages with the cascade when no talker is named (the default after window 4b)', () => {
    const t = setup();
    t.client.stage({ kind: 'urgent' });
    expect(t.socket.sentJson()).toContainEqual({
      type: 'stage',
      kind: 'urgent',
      delay_s: 0,
      talker: 'cascade',
    });
  });

  it('stages an inbox call with its arm, and a plain call without one', () => {
    const t = setup();
    t.client.stage({ kind: 'urgent', talker: 'cascade', arm: 'long' });
    t.client.stage({ kind: 'urgent', talker: 'cascade' });
    const staged = t.socket.sentJson().filter(m => m.type === 'stage');
    expect(staged[0]).toEqual({
      type: 'stage',
      kind: 'urgent',
      delay_s: 0,
      talker: 'cascade',
      arm: 'long',
    });
    expect(staged[1]).not.toHaveProperty('arm');
  });

  it('rings without capturing anything', () => {
    const t = setup();
    t.ring();
    expect(t.ringer.start).toHaveBeenCalledTimes(1);
    expect(t.startCapture).not.toHaveBeenCalled();
    expect(t.client.phase()).toBe('ringing');
  });

  it.each(['decline', 'later', 'textMe'] as const)(
    '%s captures nothing and stops the ring',
    async action => {
      const t = setup();
      t.ring();
      await t.client[action]();
      expect(t.startCapture).not.toHaveBeenCalled();
      expect(t.ringer.stop).toHaveBeenCalled();
      const wire = { decline: 'decline', later: 'later', textMe: 'text_me' }[action];
      expect(t.socket.sentJson()).toContainEqual({ type: wire, call_id: 'call-1' });
    },
  );

  it('opens the microphone once on Answer, with echo cancellation, then answers', async () => {
    const t = setup();
    t.ring();
    await t.client.answer();
    expect(t.startCapture).toHaveBeenCalledTimes(1);
    const options = t.startCapture.mock.calls[0]![0] as { audio: MediaTrackConstraints };
    expect(options.audio).toMatchObject({
      echoCancellation: true,
      noiseSuppression: true,
      channelCount: 1,
    });
    expect(t.socket.sentJson()).toContainEqual({ type: 'answer', call_id: 'call-1' });
    expect(t.ringer.stop).toHaveBeenCalled();
    await t.client.answer();
    expect(t.startCapture).toHaveBeenCalledTimes(1);
  });

  it('sends the microphone as 20 ms frames of 16 kHz PCM16, only during the call', async () => {
    const t = setup();
    t.ring();
    await t.client.answer();
    t.samples(new Float32Array(960), 48_000); // 20 ms at 48 kHz
    const binary = t.socket.sent.filter(m => typeof m !== 'string');
    expect(binary).toHaveLength(1);
    expect((binary[0] as Uint8Array).byteLength).toBe(640);
    t.socket.json({ type: 'ended', reason: 'user_requested' });
    t.samples(new Float32Array(960), 48_000);
    expect(t.socket.sent.filter(m => typeof m !== 'string')).toHaveLength(1);
  });

  it("plays the talker's audio", async () => {
    const t = setup();
    t.ring();
    await t.client.answer();
    t.socket.bytes(new ArrayBuffer(960));
    expect(t.played).toHaveLength(1);
  });

  it.each(['user_requested', 'agent_completed', 'client_closed', 'max_duration', 'transport_lost'])(
    'stops every track and the player when the call ends (%s)',
    async reason => {
      const t = setup();
      t.ring();
      await t.client.answer();
      t.socket.json({ type: 'ended', reason });
      await Promise.resolve();
      expect(t.stopCapture).toHaveBeenCalledTimes(1);
      expect(t.stopPlayer).toHaveBeenCalled();
      expect(t.client.phase()).toBe('ended');
    },
  );

  it('hangs up: tells the server and stops capture at once', async () => {
    const t = setup();
    t.ring();
    await t.client.answer();
    await t.client.hangup();
    expect(t.socket.sentJson()).toContainEqual({ type: 'hangup' });
    expect(t.stopCapture).toHaveBeenCalledTimes(1);
  });

  it('a lost connection ends the call and stops capture', async () => {
    const t = setup();
    t.ring();
    await t.client.answer();
    t.socket.close();
    await Promise.resolve();
    expect(t.stopCapture).toHaveBeenCalledTimes(1);
    expect(t.events).toContainEqual({ type: 'ended', reason: 'transport_lost' });
  });

  it('a refused microphone declines nothing silently: it hangs up and reports', async () => {
    const t = setup();
    t.startCapture.mockRejectedValueOnce(new Error('NotAllowedError'));
    t.ring();
    await t.client.answer();
    expect(t.socket.sentJson().some(m => m.type === 'answer')).toBe(false);
    expect(t.socket.sentJson()).toContainEqual({ type: 'decline', call_id: 'call-1' });
    expect(t.events.some(e => e.type === 'error')).toBe(true);
  });

  describe('measures the playback and the connection (window 2: blips)', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    it('only while in the call: pings and player stats every 2 s', async () => {
      const t = setup();
      t.ring();
      vi.advanceTimersByTime(5000);
      expect(t.socket.sentJson().some(m => m.type === 'ping' || m.type === 'player_stats')).toBe(
        false,
      );
      await t.client.answer();
      vi.advanceTimersByTime(2000);
      const ping = t.socket.sentJson().find(m => m.type === 'ping');
      expect(ping).toMatchObject({ type: 'ping', id: 1 });
      const stats = t.socket.sentJson().find(m => m.type === 'player_stats');
      expect(stats.player).toMatchObject({ underruns: 2, context_rate: 24_000, lead_secs: 0.16 });
      expect(stats.samples).toHaveLength(8); // every 250 ms
      expect(stats.samples.at(-1)).toEqual({ age_ms: 0, buffered_secs: 0.1 });
      vi.advanceTimersByTime(15);
      t.socket.json({ type: 'pong', id: ping.id, t: ping.t });
      vi.advanceTimersByTime(1985);
      const last = t.socket
        .sentJson()
        .filter(m => m.type === 'player_stats')
        .at(-1);
      expect(last.ws.rtt_ms).toEqual({ median: 15, p90: 15, max: 15, n: 1 });
      expect(last.samples).toHaveLength(8); // only the new ones
    });

    it("measures the talker frames' arrival jitter against their 20 ms pace", async () => {
      const t = setup();
      t.ring();
      await t.client.answer();
      const frame = new Uint8Array(960).buffer;
      for (const wait of [0, 20, 20, 60, 20]) {
        vi.advanceTimersByTime(wait);
        t.socket.bytes(frame);
      }
      vi.advanceTimersByTime(2000 - 120);
      const stats = t.socket.sentJson().find(m => m.type === 'player_stats');
      expect(stats.ws.jitter_ms).toMatchObject({ max: 40, n: 4 });
    });

    it('sends its last stats when the call ends, then stops measuring', async () => {
      const t = setup();
      t.ring();
      await t.client.answer();
      vi.advanceTimersByTime(500);
      t.socket.json({ type: 'ended', reason: 'user_requested' });
      const sent = t.socket.sentJson();
      expect(sent.filter(m => m.type === 'player_stats')).toHaveLength(1);
      vi.advanceTimersByTime(10_000);
      expect(t.socket.sentJson()).toHaveLength(sent.length);
    });

    it('hanging up sends the last stats before the hangup', async () => {
      const t = setup();
      t.ring();
      await t.client.answer();
      await t.client.hangup();
      const types = t.socket.sentJson().map(m => m.type);
      expect(types.slice(-2)).toEqual(['player_stats', 'hangup']);
    });
  });

  it('a ring answered elsewhere stops ringing here', () => {
    const t = setup();
    t.ring();
    t.socket.json({ type: 'ring_ended', call_id: 'call-1', outcome: 'answered_elsewhere' });
    expect(t.ringer.stop).toHaveBeenCalled();
    expect(t.client.phase()).toBe('idle');
  });
});

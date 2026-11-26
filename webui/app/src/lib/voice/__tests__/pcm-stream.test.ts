/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VUC-D1.4: the staged call's streaming audio. The microphone's samples go
 * to the conductor as 20 ms frames of 16 kHz PCM16; the talker's 24 kHz
 * PCM16 is scheduled back to back on an AudioContext.
 *
 * The AudioContext is a recording double: jsdom has no Web Audio, and what
 * is under test is when each buffer is scheduled, not that a speaker plays
 * it (nothing may be played in a test).
 */

import { describe, expect, it } from 'vitest';
import {
  CALL_FRAME_BYTES,
  CALL_IN_RATE,
  CALL_OUT_RATE,
  Pcm16Downsampler,
  StreamingPcmPlayer,
  pcm16BytesToFloat32,
} from '../pcm-stream';

function sine(rate: number, seconds: number, hz = 440, amplitude = 0.5): Float32Array {
  const out = new Float32Array(Math.round(rate * seconds));
  for (let i = 0; i < out.length; i += 1) {
    out[i] = amplitude * Math.sin((2 * Math.PI * hz * i) / rate);
  }
  return out;
}

describe('Pcm16Downsampler', () => {
  it('turns 1 s at 48 kHz into fifty 20 ms frames of 16 kHz PCM16', () => {
    const down = new Pcm16Downsampler(48_000);
    const frames = down.push(sine(48_000, 1));
    expect(frames).toHaveLength(50);
    for (const frame of frames) {
      expect(frame.byteLength).toBe(CALL_FRAME_BYTES);
    }
  });

  it('carries a remainder across pushes, whatever the block size', () => {
    const whole = new Pcm16Downsampler(44_100).push(sine(44_100, 0.5));
    const parts = new Pcm16Downsampler(44_100);
    const signal = sine(44_100, 0.5);
    const pieces: Uint8Array[] = [];
    for (let at = 0; at < signal.length; at += 1000) {
      pieces.push(...parts.push(signal.subarray(at, at + 1000)));
    }
    expect(pieces.length).toBe(whole.length);
    expect(pieces.map(p => Array.from(p))).toEqual(whole.map(p => Array.from(p)));
  });

  it('keeps the amplitude and clips out-of-range samples', () => {
    const frames = new Pcm16Downsampler(CALL_IN_RATE).push(new Float32Array(320).fill(2));
    const view = new DataView(frames[0]!.buffer);
    expect(view.getInt16(0, true)).toBe(32767);
    const tone = new Pcm16Downsampler(48_000).push(sine(48_000, 0.1, 200, 0.5));
    let peak = 0;
    for (const frame of tone) {
      const v = new DataView(frame.buffer);
      for (let i = 0; i < frame.byteLength; i += 2)
        peak = Math.max(peak, Math.abs(v.getInt16(i, true)));
    }
    expect(peak).toBeGreaterThan(0.45 * 32767);
    expect(peak).toBeLessThan(0.55 * 32767);
  });

  it('refuses a rate it cannot downsample from', () => {
    expect(() => new Pcm16Downsampler(8_000)).toThrow(RangeError);
    expect(() => new Pcm16Downsampler(0)).toThrow(RangeError);
  });
});

describe('pcm16BytesToFloat32', () => {
  it('reads little-endian PCM16', () => {
    const bytes = new Uint8Array([0xff, 0x7f, 0x00, 0x80, 0x00, 0x00]);
    expect(Array.from(pcm16BytesToFloat32(bytes.buffer))).toEqual([32767 / 32768, -1, 0]);
  });

  it('ignores a trailing odd byte', () => {
    expect(pcm16BytesToFloat32(new Uint8Array([0, 0, 1]).buffer)).toHaveLength(1);
  });
});

class RecordingContext {
  currentTime = 10;
  readonly destination = {};
  readonly started: { at: number; seconds: number }[] = [];
  readonly stopped: number[] = [];
  createBuffer(_channels: number, length: number, rate: number) {
    return { duration: length / rate, getChannelData: () => new Float32Array(length) };
  }
  createBufferSource() {
    const node = {
      buffer: null as null | { duration: number },
      connect: () => undefined,
      start: (at: number) => this.started.push({ at, seconds: node.buffer!.duration }),
      stop: () => this.stopped.push(this.currentTime),
      onended: null as null | (() => void),
    };
    return node;
  }
}

describe('StreamingPcmPlayer', () => {
  const frame = new Uint8Array((CALL_OUT_RATE / 50) * 2).buffer; // 20 ms

  it('schedules frames back to back after a short lead', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext, { leadSeconds: 0.08 });
    player.enqueue(frame);
    player.enqueue(frame);
    player.enqueue(frame);
    expect(ctx.started.map(s => +s.at.toFixed(3))).toEqual([10.08, 10.1, 10.12]);
  });

  it('starts again after a lead once it has run dry', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext, { leadSeconds: 0.08 });
    player.enqueue(frame);
    ctx.currentTime = 20;
    player.enqueue(frame);
    expect(+ctx.started[1]!.at.toFixed(3)).toBe(20.08);
  });

  it('stops everything scheduled, and playing reports it', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext);
    player.enqueue(frame);
    player.enqueue(frame);
    expect(player.playing).toBe(true);
    player.stop();
    expect(ctx.stopped).toHaveLength(2);
    expect(player.playing).toBe(false);
  });
});

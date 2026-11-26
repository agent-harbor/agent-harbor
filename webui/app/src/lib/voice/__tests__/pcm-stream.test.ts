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
  FADE_SAMPLES,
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
  sampleRate = 24_000;
  baseLatency = 0.005;
  outputLatency = 0.02;
  readonly destination = {};
  readonly started: { at: number; seconds: number; data: Float32Array }[] = [];
  readonly stopped: number[] = [];
  createBuffer(_channels: number, length: number, rate: number) {
    const data = new Float32Array(length);
    return { duration: length / rate, getChannelData: () => data };
  }
  createBufferSource() {
    const node = {
      buffer: null as null | { duration: number; getChannelData: (c: number) => Float32Array },
      connect: () => undefined,
      start: (at: number) =>
        this.started.push({
          at,
          seconds: node.buffer!.duration,
          data: node.buffer!.getChannelData(0),
        }),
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

  // Window 2's blips: a frame that comes late leaves the scheduled audio run out.
  const loud = () => {
    const bytes = new Uint8Array((CALL_OUT_RATE / 50) * 2);
    const view = new DataView(bytes.buffer);
    for (let i = 0; i < bytes.length / 2; i += 1) view.setInt16(i * 2, 16384, true);
    return bytes.buffer;
  };

  it('counts a short gap as an underrun, with the silence it made, and leads further after it', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext, {
      leadSeconds: 0.1,
      leadStepSeconds: 0.04,
    });
    player.enqueue(frame); // plays 10.10-10.12
    ctx.currentTime = 10.2; // the next frame is 80 ms late
    player.enqueue(frame);
    expect(+ctx.started[1]!.at.toFixed(3)).toBe(10.34); // now + the longer lead, 0.14
    const stats = player.stats();
    expect(stats.underruns).toBe(1);
    expect(+stats.underrun_secs.toFixed(3)).toBe(0.22); // 10.12 -> 10.34
    expect(+stats.lead_secs.toFixed(3)).toBe(0.14);
  });

  it('a long silence (between replies) is no underrun and keeps the lead', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext, { leadSeconds: 0.1 });
    player.enqueue(frame);
    ctx.currentTime = 15;
    player.enqueue(frame);
    expect(player.stats().underruns).toBe(0);
    expect(player.stats().lead_secs).toBe(0.1);
  });

  it('never leads by more than its maximum', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext, {
      leadSeconds: 0.1,
      leadStepSeconds: 0.1,
      maxLeadSeconds: 0.25,
    });
    player.enqueue(frame);
    for (let i = 0; i < 5; i += 1) {
      ctx.currentTime += 0.5; // late every time
      player.enqueue(frame);
    }
    expect(player.stats().underruns).toBe(5);
    expect(player.stats().lead_secs).toBe(0.25);
  });

  it('fades in a stream that starts after silence, and leaves back-to-back audio alone', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext);
    player.enqueue(loud());
    player.enqueue(loud());
    const [first, second] = ctx.started;
    expect(Math.abs(first!.data[0]!)).toBeLessThan(0.01); // from (almost) zero: no click
    expect(first!.data[FADE_SAMPLES]).toBeCloseTo(0.5, 5);
    expect(second!.data[0]).toBeCloseTo(0.5, 5); // continues the first: untouched
  });

  it('reports the AudioContext, its buffer level and its counters', () => {
    const ctx = new RecordingContext();
    const player = new StreamingPcmPlayer(ctx as unknown as AudioContext, { leadSeconds: 0.1 });
    expect(player.bufferedSecs()).toBe(0);
    player.enqueue(frame);
    player.enqueue(frame);
    expect(+player.bufferedSecs().toFixed(3)).toBe(0.14);
    expect(player.stats()).toMatchObject({
      underruns: 0,
      underrun_secs: 0,
      context_rate: 24_000,
      base_latency: 0.005,
      output_latency: 0.02,
      lead_secs: 0.1,
    });
  });
});

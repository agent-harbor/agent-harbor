/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Streaming PCM for a live call (VUC-D1.4, the staged agent-call demo).
 *
 * Up: the microphone's float samples, at the AudioContext's own rate, become
 * 20 ms frames of 16 kHz mono PCM16, the conductor's input format
 * (PoC/voice-mode/conductor/audio_io.py: IN_RATE, FRAME_BYTES).
 * Down: the talker's 24 kHz mono PCM16, in 20 ms messages at real-time pace,
 * is scheduled back to back on an AudioContext (OUT_RATE). A short lead
 * absorbs network jitter; when the stream runs dry the next frame starts a
 * new lead, so a gap is heard as a gap rather than as a pile-up.
 *
 * PCM16 is little-endian signed 16-bit:
 * https://www.mmsp.ece.mcgill.ca/Documents/AudioFormats/WAVE/WAVE.html
 */

export const CALL_IN_RATE = 16_000;
export const CALL_OUT_RATE = 24_000;
export const CALL_FRAME_SAMPLES = CALL_IN_RATE / 50; // 20 ms
export const CALL_FRAME_BYTES = CALL_FRAME_SAMPLES * 2;

/**
 * Downsamples float samples to 16 kHz PCM16 frames of 20 ms.
 *
 * Each output sample averages the input samples of its window (a box
 * filter), which keeps speech intelligible for recognition and avoids the
 * worst aliasing of plain decimation; the input's fractional position carries
 * across pushes, so the result does not depend on how the browser blocks the
 * audio.
 */
export class Pcm16Downsampler {
  private readonly step: number;
  private position = 0; // input samples consumed into the current output sample, fractional
  private accumulator = 0;
  private accumulated = 0;
  private readonly frame = new Int16Array(CALL_FRAME_SAMPLES);
  private filled = 0;

  constructor(readonly inputRate: number) {
    if (!Number.isFinite(inputRate) || inputRate < CALL_IN_RATE) {
      throw new RangeError(`cannot downsample from ${inputRate} Hz to ${CALL_IN_RATE} Hz`);
    }
    this.step = inputRate / CALL_IN_RATE;
  }

  /** Every whole frame the samples complete, as bytes. */
  push(samples: Float32Array): Uint8Array[] {
    const frames: Uint8Array[] = [];
    for (let i = 0; i < samples.length; i += 1) {
      const value = samples[i] ?? 0;
      this.accumulator += Number.isFinite(value) ? value : 0;
      this.accumulated += 1;
      this.position += 1;
      if (this.position >= this.step) {
        this.position -= this.step;
        this.emit(this.accumulator / this.accumulated, frames);
        this.accumulator = 0;
        this.accumulated = 0;
      }
    }
    return frames;
  }

  private emit(sample: number, frames: Uint8Array[]): void {
    const clipped = Math.max(-1, Math.min(1, sample));
    this.frame[this.filled] =
      clipped < 0 ? Math.round(clipped * 32768) : Math.round(clipped * 32767);
    this.filled += 1;
    if (this.filled === CALL_FRAME_SAMPLES) {
      const bytes = new Uint8Array(CALL_FRAME_BYTES);
      const view = new DataView(bytes.buffer);
      for (let j = 0; j < CALL_FRAME_SAMPLES; j += 1) {
        view.setInt16(j * 2, this.frame[j] ?? 0, true);
      }
      frames.push(bytes);
      this.filled = 0;
    }
  }
}

/** Little-endian PCM16 bytes as floats in [-1, 1); a trailing odd byte is ignored. */
export function pcm16BytesToFloat32(bytes: ArrayBuffer): Float32Array {
  const view = new DataView(bytes);
  const out = new Float32Array(Math.floor(bytes.byteLength / 2));
  for (let i = 0; i < out.length; i += 1) {
    out[i] = view.getInt16(i * 2, true) / 32768;
  }
  return out;
}

export interface StreamingPcmPlayerOptions {
  /** How far ahead of now a stream that (re)starts is scheduled, seconds, at first. */
  leadSeconds?: number;
  /** How much the lead grows after each underrun, seconds. */
  leadStepSeconds?: number;
  /** The lead never grows beyond this, seconds. */
  maxLeadSeconds?: number;
  /**
   * A gap shorter than this between the scheduled audio running out and the
   * next message is an underrun (the stream came late); a longer one is the
   * silence between two replies, seconds.
   */
  underrunGapSeconds?: number;
  rate?: number;
}

/** The player's counters, as the call record keeps them (call_server.py, player_stats). */
export interface StreamingPcmPlayerStats {
  underruns: number;
  underrun_secs: number;
  context_rate: number;
  base_latency: number | null;
  output_latency: number | null;
  lead_secs: number;
}

/** 5 ms at 24 kHz: removes the click of audio starting at a non-zero sample, too short to hear as a fade. */
export const FADE_SAMPLES = 120;

/**
 * Plays a stream of PCM16 messages back to back on an AudioContext.
 *
 * Window 2 (2026-11-26) heard blips in MiniCPM-o's replies. When a message
 * comes after the scheduled audio has run out (an underrun), the gap is
 * counted, with the silence it made, and the lead grows by a step (up to a
 * maximum), so a jittery connection soon has the margin it needs; a stream
 * that starts after silence fades in over FADE_SAMPLES, so it never starts
 * with a click. The first lead, 120 ms, is 40 ms more than before: on
 * m1-mini the call server and the page share a host whose load reached 20
 * in window 1, where 80 ms is one scheduling hiccup.
 */
export class StreamingPcmPlayer {
  private nextTime = 0;
  private lead: number;
  private readonly leadStep: number;
  private readonly maxLead: number;
  private readonly underrunGap: number;
  private readonly rate: number;
  private readonly scheduled = new Set<AudioBufferSourceNode>();
  private underruns = 0;
  private underrunSecs = 0;

  constructor(
    private readonly context: AudioContext,
    options: StreamingPcmPlayerOptions = {},
  ) {
    this.lead = options.leadSeconds ?? 0.12;
    this.leadStep = options.leadStepSeconds ?? 0.04;
    this.maxLead = options.maxLeadSeconds ?? 0.3;
    this.underrunGap = options.underrunGapSeconds ?? 1;
    this.rate = options.rate ?? CALL_OUT_RATE;
  }

  /** Whether anything is scheduled that has not finished. */
  get playing(): boolean {
    return this.scheduled.size > 0;
  }

  /** Seconds of audio scheduled ahead of now. */
  bufferedSecs(): number {
    return Math.max(0, this.nextTime - this.context.currentTime);
  }

  stats(): StreamingPcmPlayerStats {
    const ctx = this.context as AudioContext & { outputLatency?: number };
    return {
      underruns: this.underruns,
      underrun_secs: this.underrunSecs,
      context_rate: ctx.sampleRate,
      base_latency: typeof ctx.baseLatency === 'number' ? ctx.baseLatency : null,
      output_latency: typeof ctx.outputLatency === 'number' ? ctx.outputLatency : null,
      lead_secs: this.lead,
    };
  }

  enqueue(pcm16: ArrayBuffer): void {
    const samples = pcm16BytesToFloat32(pcm16);
    if (samples.length === 0) return;
    const now = this.context.currentTime;
    const contiguous = this.nextTime > now;
    if (!contiguous) {
      const gap = this.nextTime > 0 ? now - this.nextTime : Infinity;
      if (gap < this.underrunGap) {
        // Late: the scheduled audio ran out before this message came.
        this.underruns += 1;
        this.lead = Math.min(this.maxLead, this.lead + this.leadStep);
        this.underrunSecs += gap + this.lead;
      }
      const fade = Math.min(FADE_SAMPLES, samples.length);
      for (let i = 0; i < fade; i += 1) samples[i] = samples[i]! * ((i + 1) / (fade + 1));
    }
    const buffer = this.context.createBuffer(1, samples.length, this.rate);
    buffer.getChannelData(0).set(samples);
    const node = this.context.createBufferSource();
    node.buffer = buffer;
    node.connect(this.context.destination);
    const at = contiguous ? this.nextTime : now + this.lead;
    node.onended = () => this.scheduled.delete(node);
    this.scheduled.add(node);
    node.start(at);
    this.nextTime = at + buffer.duration;
  }

  /** Stop at once (hang-up, the end of the call). */
  stop(): void {
    for (const node of this.scheduled) {
      try {
        node.stop();
      } catch {
        // Stopping a node that already ended throws in some browsers; it is stopped either way.
      }
    }
    this.scheduled.clear();
    this.nextTime = 0;
  }
}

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
  /** How far ahead of now a stream that (re)starts is scheduled, seconds. */
  leadSeconds?: number;
  rate?: number;
}

/** Plays a stream of PCM16 messages back to back on an AudioContext. */
export class StreamingPcmPlayer {
  private nextTime = 0;
  private readonly lead: number;
  private readonly rate: number;
  private readonly scheduled = new Set<AudioBufferSourceNode>();

  constructor(
    private readonly context: AudioContext,
    options: StreamingPcmPlayerOptions = {},
  ) {
    this.lead = options.leadSeconds ?? 0.08;
    this.rate = options.rate ?? CALL_OUT_RATE;
  }

  /** Whether anything is scheduled that has not finished. */
  get playing(): boolean {
    return this.scheduled.size > 0;
  }

  enqueue(pcm16: ArrayBuffer): void {
    const samples = pcm16BytesToFloat32(pcm16);
    if (samples.length === 0) return;
    const buffer = this.context.createBuffer(1, samples.length, this.rate);
    buffer.getChannelData(0).set(samples);
    const node = this.context.createBufferSource();
    node.buffer = buffer;
    node.connect(this.context.destination);
    const now = this.context.currentTime;
    const at = this.nextTime > now ? this.nextTime : now + this.lead;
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

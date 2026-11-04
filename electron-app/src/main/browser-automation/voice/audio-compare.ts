/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Does a captured reply sound like a reference recording? Compares coarse
 * log spectrograms: per 20 ms frame (10 ms hop), the log power at 16
 * log-spaced frequencies from 150 Hz to 4 kHz (Goertzel's algorithm,
 * https://en.wikipedia.org/wiki/Goertzel_algorithm). That is independent of
 * sample rate and phase and tolerates a codec, so a reply decoded and
 * re-rendered by the browser at 48 kHz, or sent through WebRTC (Opus),
 * compares directly with the 16 kHz file it came from, while a different
 * sentence by the same voice does not match: the loudness envelope alone
 * cannot tell two sentences of the same rhythm apart, the spectrum can.
 */

import { speechBounds, type WavAudio } from './fake-microphone.js';

const FRAME_S = 0.02;
const HOP_S = 0.01;
const FREQS = Array.from({ length: 16 }, (_, i) => 150 * Math.pow(4000 / 150, i / 15));

/** Log power at {@link FREQS} for each frame of `samples`: frames × bands. */
export function logSpectrogram(samples: Float32Array, sampleRate: number): Float64Array[] {
  const frame = Math.round(FRAME_S * sampleRate);
  const hop = Math.round(HOP_S * sampleRate);
  const coeffs = FREQS.map(f => 2 * Math.cos((2 * Math.PI * f) / sampleRate));
  const out: Float64Array[] = [];
  for (let start = 0; start + frame <= samples.length; start += hop) {
    const row = new Float64Array(FREQS.length);
    for (let b = 0; b < FREQS.length; b++) {
      const c = coeffs[b];
      let s1 = 0;
      let s2 = 0;
      for (let i = 0; i < frame; i++) {
        // Hann window, so a frame's edges do not leak into every band.
        const w = 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / (frame - 1));
        const s0 = samples[start + i] * w + c * s1 - s2;
        s2 = s1;
        s1 = s0;
      }
      const power = (s1 * s1 + s2 * s2 - c * s1 * s2) / (frame * frame);
      row[b] = Math.log(power + 1e-10);
    }
    out.push(row);
  }
  return out;
}

/**
 * Pearson correlation of `a[i]` and `b[i + lag]` over the frame overlap and
 * all bands, each band centred on its own mean over the overlap. Centring per
 * band removes the spectral tilt every voice shares, so what correlates is
 * how each band rises and falls: the sounds of the sentence.
 */
function correlationAtLag(a: Float64Array[], b: Float64Array[], lag: number): number {
  const start = Math.max(0, -lag);
  const end = Math.min(a.length, b.length - lag);
  const frames = end - start;
  if (frames < 10) return Number.NaN;
  const bands = a[0].length;
  let cov = 0;
  let va = 0;
  let vb = 0;
  for (let k = 0; k < bands; k++) {
    let sa = 0;
    let sb = 0;
    for (let i = start; i < end; i++) {
      sa += a[i][k];
      sb += b[i + lag][k];
    }
    const ma = sa / frames;
    const mb = sb / frames;
    for (let i = start; i < end; i++) {
      const da = a[i][k] - ma;
      const db = b[i + lag][k] - mb;
      cov += da * db;
      va += da * da;
      vb += db * db;
    }
  }
  return va > 0 && vb > 0 ? cov / Math.sqrt(va * vb) : Number.NaN;
}

/** How well a captured reply matches its reference. */
export interface ReplyMatch {
  /** Best spectrogram correlation over lags within ±`maxLagS` (1 = identical). */
  correlation: number;
  /** The lag of the best correlation, seconds (captured relative to reference). */
  lagS: number;
  /** Audible length of each, seconds (speechBounds). */
  capturedS: number;
  referenceS: number;
}

/**
 * Compare the audible part of `captured` with the audible part of
 * `reference`. Both are cut to their audible extent first, so the lag only
 * has to absorb the 20 ms resolution of that cut (default ±0.1 s).
 *
 * @throws Error when either has no audible audio
 */
export function compareReply(
  captured: Pick<WavAudio, 'samples' | 'sampleRate'>,
  reference: Pick<WavAudio, 'samples' | 'sampleRate'>,
  maxLagS = 0.1,
): ReplyMatch {
  const cut = (a: Pick<WavAudio, 'samples' | 'sampleRate'>, what: string) => {
    const b = speechBounds(a);
    if (!b) throw new Error(`${what} has no audible audio`);
    return {
      samples: a.samples.subarray(
        Math.floor(b.onset * a.sampleRate),
        Math.ceil(b.end * a.sampleRate),
      ),
      seconds: b.end - b.onset,
    };
  };
  const c = cut(captured, 'the captured reply');
  const r = cut(reference, 'the reference');
  const sc = logSpectrogram(c.samples, captured.sampleRate);
  const sr = logSpectrogram(r.samples, reference.sampleRate);
  const maxLag = Math.round(maxLagS / HOP_S);
  let best = Number.NEGATIVE_INFINITY;
  let bestLag = 0;
  for (let lag = -maxLag; lag <= maxLag; lag++) {
    const v = correlationAtLag(sr, sc, lag);
    if (v > best) {
      best = v;
      bestLag = lag;
    }
  }
  return {
    correlation: Number.isFinite(best) ? best : 0,
    lagS: Math.round(bestLag * HOP_S * 1000) / 1000,
    capturedS: c.seconds,
    referenceS: r.seconds,
  };
}

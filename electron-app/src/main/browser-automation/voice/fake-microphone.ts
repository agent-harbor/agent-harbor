/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Virtual microphone mode for browser voice-dialogue backends
 * (specs/Voice-Backend-System.md, "Browser Voice Dialogue Backends" and
 * "Virtual Audio Strategy").
 *
 * On macOS the prototype feeds the page microphone with Chromium's own fake
 * capture device instead of a virtual CoreAudio device: the browser is started
 * with `--use-fake-device-for-media-stream` and
 * `--use-file-for-fake-audio-capture=<wav>%noloop`, so `getUserMedia()` gets a
 * device labelled "Fake Default Audio Input" that plays the WAV once, in real
 * time, from the moment the page opens it. No real microphone is opened and no
 * OS audio plumbing is needed. Chromium documents the switches in
 * media/base/media_switches.cc
 * (https://source.chromium.org/chromium/chromium/src/+/main:media/base/media_switches.cc);
 * the file is read by media/audio/fake_audio_input_stream.cc and
 * media/audio/simple_sources.cc (FileSource): a RIFF WAVE file, looped unless
 * the path ends in `%noloop`.
 *
 * The output side is muted at the browser: `--mute-audio` silences every tab
 * and `--disable-audio-output` replaces the audio output device with a fake
 * one, so Web Audio and media elements still render (and the in-page tap in
 * audio-tap.ts still hears them) but nothing reaches CoreAudio and the
 * speakers. audio-device-monitor.ts verifies that per run.
 *
 * This module also reads WAV files (RIFF PCM, 16-bit) and finds the speech in
 * them with the same rule the conductor uses for "audible": a 20 ms window
 * whose RMS exceeds 300 on the int16 scale (PoC/voice-mode/conductor,
 * `--audible-rms`), so a browser run and a conductor run measure "the end of
 * speech" and "the first audible reply" the same way.
 */

import { readFileSync } from 'fs';

/** RMS threshold on the int16 scale for "audible", the conductor's `--audible-rms` default. */
export const AUDIBLE_RMS_INT16 = 300;

/** Window length for the audible rule, in seconds (20 ms, as the conductor). */
export const AUDIBLE_WINDOW_S = 0.02;

/** A decoded PCM WAV file, mixed down to mono floats in [-1, 1). */
export interface WavAudio {
  sampleRate: number;
  channels: number;
  bitsPerSample: number;
  /** Mono samples (the channel mean), scaled to [-1, 1). */
  samples: Float32Array;
  /** Length in seconds. */
  duration: number;
}

/** Where the audible speech lies in a WAV, in seconds from its first sample. */
export interface SpeechBounds {
  /** Start of the first audible 20 ms window. */
  onset: number;
  /** End of the last audible 20 ms window. */
  end: number;
}

/**
 * Parse a RIFF WAVE buffer holding 16-bit integer PCM (the format `say -o` +
 * `afconvert -d LEI16` writes and Chromium's fake capture reads).
 *
 * Chunks other than `fmt ` and `data` are skipped; an odd-sized chunk is padded
 * to an even length (RIFF rule:
 * https://www.mmsp.ece.mcgill.ca/Documents/AudioFormats/WAVE/WAVE.html).
 *
 * @throws Error when the buffer is not a 16-bit PCM RIFF WAVE file
 */
export function parseWav(buffer: Buffer): WavAudio {
  if (buffer.length < 12 || buffer.toString('ascii', 0, 4) !== 'RIFF') {
    throw new Error('not a RIFF file');
  }
  if (buffer.toString('ascii', 8, 12) !== 'WAVE') {
    throw new Error('not a WAVE file');
  }
  let offset = 12;
  let format: { audioFormat: number; channels: number; sampleRate: number; bits: number } | null =
    null;
  let data: Buffer | null = null;
  while (offset + 8 <= buffer.length) {
    const id = buffer.toString('ascii', offset, offset + 4);
    const size = buffer.readUInt32LE(offset + 4);
    const body = offset + 8;
    if (body + size > buffer.length && id !== 'data') {
      throw new Error(`truncated WAVE chunk "${id}"`);
    }
    if (id === 'fmt ') {
      if (size < 16) throw new Error('fmt chunk too short');
      format = {
        audioFormat: buffer.readUInt16LE(body),
        channels: buffer.readUInt16LE(body + 2),
        sampleRate: buffer.readUInt32LE(body + 4),
        bits: buffer.readUInt16LE(body + 14),
      };
      // WAVE_FORMAT_EXTENSIBLE carries the real format in its sub-format GUID.
      if (format.audioFormat === 0xfffe && size >= 26) {
        format.audioFormat = buffer.readUInt16LE(body + 24);
      }
    } else if (id === 'data') {
      // Some writers leave the data size unset (streamed WAVs); take the rest.
      data = buffer.subarray(body, Math.min(buffer.length, body + size));
    }
    offset = body + size + (size % 2);
  }
  if (!format) throw new Error('WAVE file has no fmt chunk');
  if (!data) throw new Error('WAVE file has no data chunk');
  if (format.audioFormat !== 1 || format.bits !== 16) {
    throw new Error(
      `WAVE file is not 16-bit integer PCM (format ${format.audioFormat}, ${format.bits} bits)`,
    );
  }
  if (format.channels < 1 || format.sampleRate < 1) {
    throw new Error('WAVE file has no channels or no sample rate');
  }
  const frames = Math.floor(data.length / (2 * format.channels));
  const samples = new Float32Array(frames);
  for (let i = 0; i < frames; i++) {
    let sum = 0;
    for (let c = 0; c < format.channels; c++) {
      sum += data.readInt16LE((i * format.channels + c) * 2);
    }
    samples[i] = sum / format.channels / 32768;
  }
  return {
    sampleRate: format.sampleRate,
    channels: format.channels,
    bitsPerSample: format.bits,
    samples,
    duration: frames / format.sampleRate,
  };
}

/** Read and parse a 16-bit PCM WAV file. */
export function readWav(path: string): WavAudio {
  return parseWav(readFileSync(path));
}

/**
 * Encode mono float samples as a 16-bit PCM RIFF WAVE buffer (clipped to the
 * int16 range).
 */
export function encodeWav(samples: Float32Array, sampleRate: number): Buffer {
  const data = Buffer.alloc(samples.length * 2);
  for (let i = 0; i < samples.length; i++) {
    const v = Math.max(-32768, Math.min(32767, Math.round(samples[i] * 32768)));
    data.writeInt16LE(v, i * 2);
  }
  const header = Buffer.alloc(44);
  header.write('RIFF', 0, 'ascii');
  header.writeUInt32LE(36 + data.length, 4);
  header.write('WAVE', 8, 'ascii');
  header.write('fmt ', 12, 'ascii');
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20); // PCM
  header.writeUInt16LE(1, 22); // mono
  header.writeUInt32LE(sampleRate, 24);
  header.writeUInt32LE(sampleRate * 2, 28); // byte rate
  header.writeUInt16LE(2, 32); // block align
  header.writeUInt16LE(16, 34); // bits per sample
  header.write('data', 36, 'ascii');
  header.writeUInt32LE(data.length, 40);
  return Buffer.concat([header, data]);
}

/**
 * RMS per consecutive window of `windowS` seconds, on the int16 scale (so the
 * values compare directly with {@link AUDIBLE_RMS_INT16}). A last partial
 * window is zero-padded, as the conductor's `_audible_offset` does.
 */
export function windowRms(
  samples: Float32Array,
  sampleRate: number,
  windowS = AUDIBLE_WINDOW_S,
): Float64Array {
  const win = Math.max(1, Math.round(sampleRate * windowS));
  const n = Math.ceil(samples.length / win);
  const out = new Float64Array(n);
  for (let w = 0; w < n; w++) {
    let sum = 0;
    const end = Math.min(samples.length, (w + 1) * win);
    for (let i = w * win; i < end; i++) {
      const v = samples[i] * 32768;
      sum += v * v;
    }
    out[w] = Math.sqrt(sum / win);
  }
  return out;
}

/**
 * The audible speech in `audio`: from the start of the first 20 ms window
 * above `thresholdRms` to the end of the last one. Null when nothing is
 * audible.
 */
export function speechBounds(
  audio: Pick<WavAudio, 'samples' | 'sampleRate'>,
  thresholdRms = AUDIBLE_RMS_INT16,
): SpeechBounds | null {
  const rms = windowRms(audio.samples, audio.sampleRate);
  let first = -1;
  let last = -1;
  for (let i = 0; i < rms.length; i++) {
    if (rms[i] > thresholdRms) {
      if (first < 0) first = i;
      last = i;
    }
  }
  if (first < 0) return null;
  const win = Math.max(1, Math.round(audio.sampleRate * AUDIBLE_WINDOW_S)) / audio.sampleRate;
  return {
    onset: first * win,
    end: Math.min(audio.samples.length / audio.sampleRate, (last + 1) * win),
  };
}

/**
 * Prepend `leadS` and append `tailS` seconds of silence. Provider pages need a
 * moment after the microphone opens before they listen (connection set-up, an
 * "I'm listening" chime), and the fake device starts playing the file the
 * moment the page opens it, so the fed file starts with silence.
 */
export function padWithSilence(audio: WavAudio, leadS: number, tailS: number): Float32Array {
  if (leadS < 0 || tailS < 0) throw new Error('silence padding must be non-negative');
  const lead = Math.round(leadS * audio.sampleRate);
  const tail = Math.round(tailS * audio.sampleRate);
  const out = new Float32Array(lead + audio.samples.length + tail);
  out.set(audio.samples, lead);
  return out;
}

/**
 * Chromium switches that make `getUserMedia()` return the fake capture device
 * playing `wavPath` (once, unless `loop`), and grant the media permission
 * without a prompt (`--use-fake-ui-for-media-stream`).
 *
 * @throws Error when the path contains a `%`, which Chromium would read as the
 *   start of an option suffix
 */
export function fakeMicrophoneArgs(wavPath: string, options: { loop?: boolean } = {}): string[] {
  if (wavPath.includes('%')) {
    throw new Error(`fake microphone WAV path must not contain "%": ${wavPath}`);
  }
  return [
    '--use-fake-ui-for-media-stream',
    '--use-fake-device-for-media-stream',
    `--use-file-for-fake-audio-capture=${wavPath}${options.loop ? '' : '%noloop'}`,
  ];
}

/**
 * Chromium switches that keep every sound inside the browser: tabs muted and
 * the audio output device replaced by a fake one. With these, Web Audio and
 * media elements still render in real time (the in-page tap hears them), but
 * CoreAudio never gets an output stream (verified per run by
 * audio-device-monitor.ts).
 */
export const SILENT_OUTPUT_ARGS: readonly string[] = Object.freeze([
  '--mute-audio',
  '--disable-audio-output',
]);

/**
 * Lets pages start audio without a user gesture. The voice backend clicks the
 * provider's voice button itself (a gesture), but the in-page tap's own
 * capture AudioContext may be created from a script callback; without this it
 * could start suspended and record nothing.
 */
export const AUTOPLAY_ARGS: readonly string[] = Object.freeze([
  '--autoplay-policy=no-user-gesture-required',
]);

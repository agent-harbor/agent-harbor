/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export const WAV_CONTENT_TYPE = 'audio/wav';

const WAV_HEADER_BYTES = 44;
const PCM_BYTES_PER_SAMPLE = 2;
const DEFAULT_CHUNK_DURATION_MS = 1000;
const SCRIPT_PROCESSOR_BUFFER_SIZE = 4096;

export interface VoiceCaptureChunk {
  audioBase64: string;
  contentType: typeof WAV_CONTENT_TYPE;
  sampleRateHz: number;
  sampleCount: number;
}

export interface VoiceCaptureStartOptions {
  chunkDurationMs?: number;
  /** Bounded WAV chunks (the REST chunk bridge). Optional when `onSamples` streams instead. */
  onChunk?: (chunk: VoiceCaptureChunk) => void;
  /** Every block of raw samples as captured, at `sampleRateHz` (a live call's stream). */
  onSamples?: (samples: Float32Array, sampleRateHz: number) => void;
  onCaptureState?: (state: 'listening' | 'user-speaking') => void;
  /**
   * The audio constraints for `getUserMedia`; `true` (the default) is the
   * browser's defaults. A call asks for echo cancellation explicitly, since
   * the talker's voice plays while the microphone is open.
   * https://developer.mozilla.org/docs/Web/API/MediaTrackConstraints/echoCancellation
   */
  audio?: true | MediaTrackConstraints;
  /** The ScriptProcessor block size: smaller is lower latency (a live call uses 1024). */
  bufferSize?: 256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384;
  /**
   * A microphone stream already opened (a call's, opened on Answer): captured
   * from instead of asking `getUserMedia` again, and stopped with the capture.
   */
  stream?: MediaStream;
}

export interface VoiceCaptureController {
  stop: () => Promise<VoiceCaptureChunk | null>;
}

type AudioContextConstructor = new () => AudioContext;
type BufferConstructorLike = {
  from: (bytes: Uint8Array) => { toString: (encoding: 'base64') => string };
};

interface WindowWithWebkitAudioContext extends Window {
  AudioContext?: AudioContextConstructor;
  webkitAudioContext?: AudioContextConstructor;
}

export class VoiceCaptureUnavailableError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'VoiceCaptureUnavailableError';
  }
}

/**
 * Encodes mono floating-point PCM samples as little-endian PCM16 WAV bytes.
 *
 * See the RIFF/WAVE PCM layout:
 * https://www.mmsp.ece.mcgill.ca/Documents/AudioFormats/WAVE/WAVE.html
 */
export function encodeMonoPcm16Wav(
  samples: Float32Array | readonly number[],
  sampleRateHz: number,
): Uint8Array {
  if (!Number.isSafeInteger(sampleRateHz) || sampleRateHz <= 0) {
    throw new RangeError('sampleRateHz must be a positive integer');
  }

  const dataBytes = samples.length * PCM_BYTES_PER_SAMPLE;
  const bytes = new Uint8Array(WAV_HEADER_BYTES + dataBytes);
  const view = new DataView(bytes.buffer);

  writeAscii(bytes, 0, 'RIFF');
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(bytes, 8, 'WAVE');
  writeAscii(bytes, 12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRateHz, true);
  view.setUint32(28, sampleRateHz * PCM_BYTES_PER_SAMPLE, true);
  view.setUint16(32, PCM_BYTES_PER_SAMPLE, true);
  view.setUint16(34, 16, true);
  writeAscii(bytes, 36, 'data');
  view.setUint32(40, dataBytes, true);

  for (let index = 0; index < samples.length; index += 1) {
    const sample = Number.isFinite(samples[index] ?? 0) ? (samples[index] ?? 0) : 0;
    const clipped = Math.max(-1, Math.min(1, sample));
    const pcm = clipped < 0 ? Math.round(clipped * 32768) : Math.round(clipped * 32767);
    view.setInt16(WAV_HEADER_BYTES + index * PCM_BYTES_PER_SAMPLE, pcm, true);
  }

  return bytes;
}

export function encodeMonoPcm16WavBase64(
  samples: Float32Array | readonly number[],
  sampleRateHz: number,
): string {
  return bytesToBase64(encodeMonoPcm16Wav(samples, sampleRateHz));
}

/**
 * Starts browser microphone capture and emits bounded mono WAV chunks.
 *
 * This function intentionally asks for `getUserMedia({ audio: true })` only
 * from the call site that handles an explicit user start gesture.
 */
export async function startBrowserVoiceCapture(
  options: VoiceCaptureStartOptions,
): Promise<VoiceCaptureController> {
  const mediaDevices = globalThis.navigator?.mediaDevices;
  if (!options.stream && !mediaDevices?.getUserMedia) {
    throw new VoiceCaptureUnavailableError('Browser microphone capture API is unavailable');
  }

  const audioContextConstructor = resolveAudioContextConstructor();
  if (!audioContextConstructor) {
    throw new VoiceCaptureUnavailableError('Web Audio API is unavailable');
  }

  let stream: MediaStream | null = null;
  let audioContext: AudioContext | null = null;
  let source: MediaStreamAudioSourceNode | null = null;
  let processor: ScriptProcessorNode | null = null;
  let stopped = false;

  try {
    stream = options.stream ?? (await mediaDevices!.getUserMedia({ audio: options.audio ?? true }));
    audioContext = new audioContextConstructor();
    const sampleRateHz = audioContext.sampleRate;
    const chunker = new PcmChunker(
      sampleRateHz,
      options.chunkDurationMs ?? DEFAULT_CHUNK_DURATION_MS,
    );
    source = audioContext.createMediaStreamSource(stream);
    processor = audioContext.createScriptProcessor(
      options.bufferSize ?? SCRIPT_PROCESSOR_BUFFER_SIZE,
      1,
      1,
    );

    processor.onaudioprocess = event => {
      if (stopped) {
        return;
      }
      const input = event.inputBuffer.getChannelData(0);
      options.onCaptureState?.(hasAudibleSample(input) ? 'user-speaking' : 'listening');
      options.onSamples?.(input, sampleRateHz);
      if (options.onChunk) {
        for (const samples of chunker.push(input)) {
          options.onChunk(createVoiceCaptureChunk(samples, sampleRateHz));
        }
      }
    };

    source.connect(processor);
    processor.connect(audioContext.destination);
    if (audioContext.state === 'suspended') {
      await audioContext.resume();
    }

    const activeStream = stream;
    const activeAudioContext = audioContext;
    const activeSource = source;
    const activeProcessor = processor;

    return {
      stop: async () => {
        if (stopped) {
          return null;
        }
        stopped = true;
        activeProcessor.onaudioprocess = null;
        disconnectNode(activeProcessor);
        disconnectNode(activeSource);
        stopStreamTracks(activeStream);
        const remaining = chunker.flush();
        if (activeAudioContext.state !== 'closed') {
          await activeAudioContext.close();
        }
        return remaining ? createVoiceCaptureChunk(remaining, sampleRateHz) : null;
      },
    };
  } catch (error) {
    stopped = true;
    if (processor) {
      processor.onaudioprocess = null;
      disconnectNode(processor);
    }
    if (source) {
      disconnectNode(source);
    }
    if (stream) {
      stopStreamTracks(stream);
    }
    if (audioContext && audioContext.state !== 'closed') {
      await audioContext.close().catch(() => undefined);
    }
    throw error;
  }
}

class PcmChunker {
  private readonly targetSamples: number;
  private readonly segments: Float32Array[] = [];
  private bufferedSamples = 0;

  constructor(sampleRateHz: number, chunkDurationMs: number) {
    if (!Number.isFinite(chunkDurationMs) || chunkDurationMs <= 0) {
      throw new RangeError('chunkDurationMs must be positive');
    }
    this.targetSamples = Math.max(1, Math.round((sampleRateHz * chunkDurationMs) / 1000));
  }

  push(input: Float32Array): Float32Array[] {
    this.segments.push(new Float32Array(input));
    this.bufferedSamples += input.length;

    const chunks: Float32Array[] = [];
    while (this.bufferedSamples >= this.targetSamples) {
      chunks.push(this.take(this.targetSamples));
    }
    return chunks;
  }

  flush(): Float32Array | null {
    if (this.bufferedSamples === 0) {
      return null;
    }
    return this.take(this.bufferedSamples);
  }

  private take(sampleCount: number): Float32Array {
    const output = new Float32Array(sampleCount);
    let outputOffset = 0;

    while (outputOffset < sampleCount) {
      const segment = this.segments[0];
      if (!segment) {
        break;
      }
      const remainingOutput = sampleCount - outputOffset;
      if (segment.length <= remainingOutput) {
        output.set(segment, outputOffset);
        outputOffset += segment.length;
        this.segments.shift();
      } else {
        output.set(segment.subarray(0, remainingOutput), outputOffset);
        this.segments[0] = segment.subarray(remainingOutput);
        outputOffset += remainingOutput;
      }
    }

    this.bufferedSamples -= outputOffset;
    return output;
  }
}

function createVoiceCaptureChunk(samples: Float32Array, sampleRateHz: number): VoiceCaptureChunk {
  return {
    audioBase64: encodeMonoPcm16WavBase64(samples, sampleRateHz),
    contentType: WAV_CONTENT_TYPE,
    sampleRateHz,
    sampleCount: samples.length,
  };
}

function resolveAudioContextConstructor(): AudioContextConstructor | undefined {
  if (typeof window === 'undefined') {
    return undefined;
  }
  const browserWindow = window as WindowWithWebkitAudioContext;
  return browserWindow.AudioContext ?? browserWindow.webkitAudioContext;
}

function hasAudibleSample(samples: Float32Array): boolean {
  for (let index = 0; index < samples.length; index += 1) {
    if (Math.abs(samples[index] ?? 0) >= 0.01) {
      return true;
    }
  }
  return false;
}

function disconnectNode(node: AudioNode): void {
  try {
    node.disconnect();
  } catch {
    // Disconnect is best-effort because browsers throw when a node is already detached.
  }
}

function stopStreamTracks(stream: MediaStream): void {
  for (const track of stream.getTracks()) {
    track.stop();
  }
}

function writeAscii(bytes: Uint8Array, offset: number, value: string): void {
  for (let index = 0; index < value.length; index += 1) {
    bytes[offset + index] = value.charCodeAt(index);
  }
}

function bytesToBase64(bytes: Uint8Array): string {
  if (typeof btoa === 'function') {
    let binary = '';
    const chunkSize = 0x8000;
    for (let index = 0; index < bytes.length; index += chunkSize) {
      binary += String.fromCharCode(...bytes.subarray(index, index + chunkSize));
    }
    return btoa(binary);
  }

  const bufferConstructor = (globalThis as typeof globalThis & { Buffer?: BufferConstructorLike })
    .Buffer;
  if (bufferConstructor) {
    return bufferConstructor.from(bytes).toString('base64');
  }

  throw new VoiceCaptureUnavailableError('No base64 encoder is available');
}

/**
 * A voice-message recorder over {@link startBrowserVoiceCapture}: the chunks
 * captured between start and stop make one clip (the task page composer's
 * `VoiceRecorder`).
 */
export function createBrowserVoiceRecorder(): {
  start(): Promise<{
    stop(): Promise<{ name: string; sizeBytes: number; durationMs: number } | null>;
  }>;
} {
  let clips = 0;
  return {
    start: async () => {
      const chunks: VoiceCaptureChunk[] = [];
      const controller = await startBrowserVoiceCapture({ onChunk: chunk => chunks.push(chunk) });
      return {
        stop: async () => {
          const last = await controller.stop();
          if (last) chunks.push(last);
          const samples = chunks.reduce((n, c) => n + c.sampleCount, 0);
          if (samples === 0) return null;
          const rate = chunks[0]!.sampleRateHz;
          return {
            name: `voice-${++clips}.wav`,
            sizeBytes: WAV_HEADER_BYTES + samples * PCM_BYTES_PER_SAMPLE,
            durationMs: Math.round((samples / rate) * 1000),
          };
        },
      };
    },
  };
}

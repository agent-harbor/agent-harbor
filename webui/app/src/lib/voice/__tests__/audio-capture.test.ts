/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { encodeMonoPcm16Wav, startBrowserVoiceCapture } from '../audio-capture';

function ascii(bytes: Uint8Array, start: number, length: number): string {
  return String.fromCharCode(...bytes.subarray(start, start + length));
}

const originalMediaDevicesDescriptor = Object.getOwnPropertyDescriptor(
  globalThis.navigator,
  'mediaDevices',
);
const originalAudioContextDescriptor = Object.getOwnPropertyDescriptor(window, 'AudioContext');
const originalWebkitAudioContextDescriptor = Object.getOwnPropertyDescriptor(
  window,
  'webkitAudioContext',
);

class MockAudioContext {
  readonly sampleRate = 16_000;
  state: AudioContextState = 'running';
  readonly destination = {} as AudioDestinationNode;
  readonly source = {
    connect: vi.fn(),
    disconnect: vi.fn(),
  };
  readonly processor = {
    onaudioprocess: null as ((event: AudioProcessingEvent) => void) | null,
    connect: vi.fn(),
    disconnect: vi.fn(),
  };
  readonly createMediaStreamSource = vi.fn(() => this.source);
  readonly createScriptProcessor = vi.fn(() => this.processor);
  readonly resume = vi.fn(async () => {
    this.state = 'running';
  });
  readonly close = vi.fn(async () => {
    this.state = 'closed';
  });
}

function installCaptureMocks(createAudioContext: () => MockAudioContext) {
  const trackStop = vi.fn();
  const stream = {
    getTracks: vi.fn(() => [{ stop: trackStop }]),
  } as unknown as MediaStream;
  const getUserMedia = vi.fn(async () => stream);
  const audioContextConstructor = vi.fn(createAudioContext);

  Object.defineProperty(globalThis.navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia },
  });
  Object.defineProperty(window, 'AudioContext', {
    configurable: true,
    value: audioContextConstructor,
  });
  Object.defineProperty(window, 'webkitAudioContext', {
    configurable: true,
    value: undefined,
  });

  return { audioContextConstructor, getUserMedia, stream, trackStop };
}

function emitAudioProcess(context: MockAudioContext, samples: Float32Array): void {
  context.processor.onaudioprocess?.({
    inputBuffer: {
      getChannelData: vi.fn(() => samples),
    },
  } as unknown as AudioProcessingEvent);
}

afterEach(() => {
  vi.restoreAllMocks();
  restoreProperty(globalThis.navigator, 'mediaDevices', originalMediaDevicesDescriptor);
  restoreProperty(window, 'AudioContext', originalAudioContextDescriptor);
  restoreProperty(window, 'webkitAudioContext', originalWebkitAudioContextDescriptor);
});

function restoreProperty(
  target: object,
  property: PropertyKey,
  descriptor: PropertyDescriptor | undefined,
): void {
  if (descriptor) {
    Object.defineProperty(target, property, descriptor);
  } else {
    Reflect.deleteProperty(target, property);
  }
}

describe('encodeMonoPcm16Wav', () => {
  it('writes a RIFF/WAVE PCM16 mono header', () => {
    const wav = encodeMonoPcm16Wav(new Float32Array([0, 0.5, -0.5]), 16_000);
    const view = new DataView(wav.buffer);

    expect(ascii(wav, 0, 4)).toBe('RIFF');
    expect(view.getUint32(4, true)).toBe(42);
    expect(ascii(wav, 8, 4)).toBe('WAVE');
    expect(ascii(wav, 12, 4)).toBe('fmt ');
    expect(view.getUint32(16, true)).toBe(16);
    expect(view.getUint16(20, true)).toBe(1);
    expect(view.getUint16(22, true)).toBe(1);
    expect(view.getUint32(24, true)).toBe(16_000);
    expect(view.getUint32(28, true)).toBe(32_000);
    expect(view.getUint16(32, true)).toBe(2);
    expect(view.getUint16(34, true)).toBe(16);
    expect(ascii(wav, 36, 4)).toBe('data');
  });

  it('reports PCM data length from the sample count', () => {
    const samples = new Float32Array(800);
    const wav = encodeMonoPcm16Wav(samples, 8_000);
    const view = new DataView(wav.buffer);

    expect(wav.byteLength).toBe(44 + samples.length * 2);
    expect(view.getUint32(40, true)).toBe(samples.length * 2);
  });

  it('stores the requested sample rate in the WAV header', () => {
    const wav = encodeMonoPcm16Wav(new Float32Array(1), 48_000);
    const view = new DataView(wav.buffer);

    expect(view.getUint32(24, true)).toBe(48_000);
    expect(view.getUint32(28, true)).toBe(96_000);
  });

  it('clips non-finite and out-of-range samples into PCM16 range', () => {
    const wav = encodeMonoPcm16Wav(
      new Float32Array([-2, -1, -0.5, Number.NaN, 0, 0.5, 1, 2, Number.POSITIVE_INFINITY]),
      16_000,
    );
    const view = new DataView(wav.buffer);
    const pcmAt = (index: number) => view.getInt16(44 + index * 2, true);

    expect(pcmAt(0)).toBe(-32768);
    expect(pcmAt(1)).toBe(-32768);
    expect(pcmAt(2)).toBe(-16384);
    expect(pcmAt(3)).toBe(0);
    expect(pcmAt(4)).toBe(0);
    expect(pcmAt(5)).toBe(16384);
    expect(pcmAt(6)).toBe(32767);
    expect(pcmAt(7)).toBe(32767);
    expect(pcmAt(8)).toBe(0);
  });

  it('rejects invalid sample rates', () => {
    expect(() => encodeMonoPcm16Wav(new Float32Array(1), 0)).toThrow(RangeError);
    expect(() => encodeMonoPcm16Wav(new Float32Array(1), 44_100.5)).toThrow(RangeError);
  });
});

describe('startBrowserVoiceCapture', () => {
  it('requests microphone capture on start, emits bounded chunks, and releases resources on stop', async () => {
    let context!: MockAudioContext;
    const { getUserMedia, trackStop } = installCaptureMocks(() => {
      context = new MockAudioContext();
      return context;
    });
    const onChunk = vi.fn();
    const onCaptureState = vi.fn();

    const controller = await startBrowserVoiceCapture({
      chunkDurationMs: 1,
      onChunk,
      onCaptureState,
    });

    expect(getUserMedia).toHaveBeenCalledTimes(1);
    expect(getUserMedia).toHaveBeenCalledWith({ audio: true });
    expect(context.createScriptProcessor).toHaveBeenCalledWith(4096, 1, 1);
    expect(context.source.connect).toHaveBeenCalledWith(context.processor);
    expect(context.processor.connect).toHaveBeenCalledWith(context.destination);

    emitAudioProcess(context, new Float32Array(16).fill(0.25));

    expect(onCaptureState).toHaveBeenCalledWith('user-speaking');
    expect(onChunk).toHaveBeenCalledTimes(1);
    expect(onChunk).toHaveBeenCalledWith(
      expect.objectContaining({
        contentType: 'audio/wav',
        sampleRateHz: 16_000,
        sampleCount: 16,
      }),
    );

    await expect(controller.stop()).resolves.toBeNull();

    expect(context.processor.onaudioprocess).toBeNull();
    expect(context.processor.disconnect).toHaveBeenCalledTimes(1);
    expect(context.source.disconnect).toHaveBeenCalledTimes(1);
    expect(trackStop).toHaveBeenCalledTimes(1);
    expect(context.close).toHaveBeenCalledTimes(1);
  });

  it('captures from a stream it is given without asking for the microphone again', async () => {
    let context!: MockAudioContext;
    const { getUserMedia } = installCaptureMocks(() => {
      context = new MockAudioContext();
      return context;
    });
    const givenStop = vi.fn();
    const given = { getTracks: vi.fn(() => [{ stop: givenStop }]) } as unknown as MediaStream;
    const controller = await startBrowserVoiceCapture({ stream: given, onChunk: vi.fn() });
    expect(getUserMedia).not.toHaveBeenCalled();
    expect(context.createMediaStreamSource).toHaveBeenCalledWith(given);
    await controller.stop();
    expect(givenStop).toHaveBeenCalledTimes(1);
  });

  it('flushes buffered audio as a final WAV chunk on stop', async () => {
    let context!: MockAudioContext;
    installCaptureMocks(() => {
      context = new MockAudioContext();
      return context;
    });
    const controller = await startBrowserVoiceCapture({
      chunkDurationMs: 1000,
      onChunk: vi.fn(),
    });

    emitAudioProcess(context, new Float32Array(20).fill(0.1));

    await expect(controller.stop()).resolves.toMatchObject({
      contentType: 'audio/wav',
      sampleRateHz: 16_000,
      sampleCount: 20,
    });
  });

  it('releases acquired media resources when Web Audio setup fails', async () => {
    let context!: MockAudioContext;
    const { trackStop } = installCaptureMocks(() => {
      context = new MockAudioContext();
      context.createScriptProcessor.mockImplementation(() => {
        throw new Error('processor failed');
      });
      return context;
    });

    await expect(
      startBrowserVoiceCapture({
        onChunk: vi.fn(),
      }),
    ).rejects.toThrow('processor failed');

    expect(context.source.disconnect).toHaveBeenCalledTimes(1);
    expect(trackStop).toHaveBeenCalledTimes(1);
    expect(context.close).toHaveBeenCalledTimes(1);
  });
});

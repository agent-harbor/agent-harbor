/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createAssistantAudioPlayback } from '../assistant-audio-playback';

type AudioEventName = 'ended' | 'error';

class MockAudioElement {
  static instances: MockAudioElement[] = [];

  readonly listeners = new Map<AudioEventName, EventListener>();
  readonly play = vi.fn(async () => undefined);
  readonly pause = vi.fn();
  readonly removeAttribute = vi.fn();
  readonly load = vi.fn();

  constructor(readonly src: string) {
    MockAudioElement.instances.push(this);
  }

  addEventListener(type: AudioEventName, listener: EventListener): void {
    this.listeners.set(type, listener);
  }

  removeEventListener(type: AudioEventName): void {
    this.listeners.delete(type);
  }

  emit(type: AudioEventName): void {
    this.listeners.get(type)?.(new Event(type));
  }
}

const originalAudioDescriptor = Object.getOwnPropertyDescriptor(globalThis, 'Audio');
const originalCreateObjectUrlDescriptor = Object.getOwnPropertyDescriptor(URL, 'createObjectURL');
const originalRevokeObjectUrlDescriptor = Object.getOwnPropertyDescriptor(URL, 'revokeObjectURL');

afterEach(() => {
  MockAudioElement.instances = [];
  vi.restoreAllMocks();
  restoreProperty(globalThis, 'Audio', originalAudioDescriptor);
  restoreProperty(URL, 'createObjectURL', originalCreateObjectUrlDescriptor);
  restoreProperty(URL, 'revokeObjectURL', originalRevokeObjectUrlDescriptor);
});

function installPlaybackApis() {
  let objectUrlIndex = 0;
  const createObjectURL = vi.fn(() => {
    const objectUrl = `blob:assistant-audio-${objectUrlIndex}`;
    objectUrlIndex += 1;
    return objectUrl;
  });
  const revokeObjectURL = vi.fn();

  Object.defineProperty(globalThis, 'Audio', {
    configurable: true,
    value: MockAudioElement,
  });
  Object.defineProperty(URL, 'createObjectURL', {
    configurable: true,
    value: createObjectURL,
  });
  Object.defineProperty(URL, 'revokeObjectURL', {
    configurable: true,
    value: revokeObjectURL,
  });

  return { createObjectURL, revokeObjectURL };
}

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

describe('createAssistantAudioPlayback', () => {
  it('plays valid base64 audio payloads through object URLs', async () => {
    const { createObjectURL, revokeObjectURL } = installPlaybackApis();
    const playback = createAssistantAudioPlayback();

    const result = playback.play({
      type: 'assistantAudio',
      audioBase64: 'AQIDBA==',
      contentType: 'audio/wav',
    });
    await Promise.resolve();

    expect(MockAudioElement.instances).toHaveLength(1);
    expect(MockAudioElement.instances[0]?.src).toBe('blob:assistant-audio-0');
    expect(MockAudioElement.instances[0]?.play).toHaveBeenCalledTimes(1);
    expect(createObjectURL).toHaveBeenCalledWith(expect.any(Blob));

    MockAudioElement.instances[0]?.emit('ended');

    await expect(result).resolves.toBe(true);
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:assistant-audio-0');
  });

  it('plays generic preview audio payloads without assistant event metadata', async () => {
    const { createObjectURL, revokeObjectURL } = installPlaybackApis();
    const playback = createAssistantAudioPlayback();

    const result = playback.playAudio({
      audioBase64: 'UklGRg==',
      contentType: 'audio/wav',
    });
    await Promise.resolve();

    expect(MockAudioElement.instances).toHaveLength(1);
    expect(createObjectURL).toHaveBeenCalledWith(expect.any(Blob));

    MockAudioElement.instances[0]?.emit('ended');

    await expect(result).resolves.toBe(true);
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:assistant-audio-0');
  });

  it('stops current playback and revokes the active object URL', async () => {
    const { revokeObjectURL } = installPlaybackApis();
    const playback = createAssistantAudioPlayback();

    const result = playback.play({
      type: 'assistantAudio',
      audioBase64: 'AQIDBA==',
      contentType: 'audio/wav',
    });
    await Promise.resolve();

    expect(MockAudioElement.instances).toHaveLength(1);
    playback.stop();

    await expect(result).resolves.toBe(false);
    expect(MockAudioElement.instances[0]?.pause).toHaveBeenCalledTimes(1);
    expect(MockAudioElement.instances[0]?.removeAttribute).toHaveBeenCalledWith('src');
    expect(MockAudioElement.instances[0]?.load).toHaveBeenCalledTimes(1);
    expect(revokeObjectURL).toHaveBeenCalledWith('blob:assistant-audio-0');
  });

  it('handles missing payloads and unsupported browser APIs as no-ops', async () => {
    const { createObjectURL } = installPlaybackApis();
    const playback = createAssistantAudioPlayback();

    await expect(
      playback.play({
        audioBase64: 'AQIDBA==',
        contentType: 'audio/wav',
      }),
    ).resolves.toBe(false);
    await expect(
      playback.play({
        type: 'assistantAudio',
        audioBase64: 'AQIDBA==',
      }),
    ).resolves.toBe(false);
    await expect(playback.play({ type: 'assistantAudio', contentType: 'audio/wav' })).resolves.toBe(
      false,
    );
    expect(createObjectURL).not.toHaveBeenCalled();

    Reflect.deleteProperty(globalThis, 'Audio');

    await expect(
      playback.play({
        type: 'assistantAudio',
        audioBase64: 'AQIDBA==',
        contentType: 'audio/wav',
      }),
    ).resolves.toBe(false);
  });

  it('revokes object URLs if audio element creation fails', async () => {
    const { revokeObjectURL } = installPlaybackApis();
    function ThrowingAudioElement() {
      throw new Error('audio unavailable');
    }
    Object.defineProperty(globalThis, 'Audio', {
      configurable: true,
      value: ThrowingAudioElement,
    });
    const playback = createAssistantAudioPlayback();

    await expect(
      playback.play({
        type: 'assistantAudio',
        audioBase64: 'AQIDBA==',
        contentType: 'audio/wav',
      }),
    ).resolves.toBe(false);

    expect(revokeObjectURL).toHaveBeenCalledWith('blob:assistant-audio-0');
  });

  it('revokes object URLs when browser playback fails', async () => {
    const { revokeObjectURL } = installPlaybackApis();
    const playbackError = new Error('autoplay blocked');
    class RejectingAudioElement extends MockAudioElement {
      override readonly play = vi.fn(async () => {
        throw playbackError;
      });
    }
    Object.defineProperty(globalThis, 'Audio', {
      configurable: true,
      value: RejectingAudioElement,
    });
    const playback = createAssistantAudioPlayback();

    await expect(
      playback.play({
        type: 'assistantAudio',
        audioBase64: 'AQIDBA==',
        contentType: 'audio/wav',
      }),
    ).resolves.toBe(false);

    expect(revokeObjectURL).toHaveBeenCalledWith('blob:assistant-audio-0');
  });
});

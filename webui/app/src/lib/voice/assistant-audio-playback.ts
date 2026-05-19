/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { VoiceCallAssistantAudioEventResponse } from '~/lib/api';

export type AssistantAudioPlaybackPayload = Pick<
  Partial<VoiceCallAssistantAudioEventResponse>,
  'type' | 'audioBase64' | 'contentType'
>;

export interface VoiceAudioPlaybackPayload {
  audioBase64?: string | undefined;
  contentType?: string | undefined;
}

export interface AssistantAudioPlaybackController {
  play: (payload: AssistantAudioPlaybackPayload) => Promise<boolean>;
  playAudio: (payload: VoiceAudioPlaybackPayload) => Promise<boolean>;
  stop: () => void;
  dispose: () => void;
}

interface ActivePlayback {
  audio: HTMLAudioElement;
  finish: (played: boolean) => void;
}

type BufferConstructorLike = {
  from: (value: string, encoding: 'base64') => Uint8Array;
};

export function createAssistantAudioPlayback(): AssistantAudioPlaybackController {
  return new BrowserAssistantAudioPlayback();
}

class BrowserAssistantAudioPlayback implements AssistantAudioPlaybackController {
  private active: ActivePlayback | null = null;
  private generation = 0;
  private queue: Promise<void> = Promise.resolve();

  play(payload: AssistantAudioPlaybackPayload): Promise<boolean> {
    if (payload.type !== 'assistantAudio') {
      return Promise.resolve(false);
    }
    return this.playAudio(payload);
  }

  playAudio(payload: VoiceAudioPlaybackPayload): Promise<boolean> {
    const playbackGeneration = this.generation;
    const playback = this.queue.then(() => this.playAudioNow(payload, playbackGeneration));
    this.queue = playback.then(
      () => undefined,
      () => undefined,
    );
    return playback;
  }

  stop(): void {
    this.generation += 1;
    this.queue = Promise.resolve();
    this.releaseActive(false);
  }

  dispose(): void {
    this.stop();
  }

  private async playAudioNow(
    payload: VoiceAudioPlaybackPayload,
    playbackGeneration: number,
  ): Promise<boolean> {
    if (playbackGeneration !== this.generation) {
      return false;
    }
    const browserApis = resolveBrowserPlaybackApis();
    if (
      !browserApis ||
      !payload.audioBase64 ||
      payload.audioBase64.trim().length === 0 ||
      !payload.contentType ||
      payload.contentType.trim().length === 0
    ) {
      return false;
    }

    const audioBytes = decodeBase64(payload.audioBase64);
    if (!audioBytes || playbackGeneration !== this.generation) {
      return false;
    }

    let objectUrl: string;
    let audio: HTMLAudioElement;
    try {
      objectUrl = browserApis.createObjectUrl(
        new Blob([toArrayBuffer(audioBytes)], { type: payload.contentType }),
      );
    } catch {
      return false;
    }
    try {
      audio = new browserApis.Audio(objectUrl);
    } catch {
      browserApis.revokeObjectUrl(objectUrl);
      return false;
    }

    return new Promise<boolean>(resolve => {
      let settled = false;
      const finish = (played: boolean) => {
        if (settled) {
          return;
        }
        settled = true;
        audio.removeEventListener('ended', onEnded);
        audio.removeEventListener('error', onError);
        if (this.active?.audio === audio) {
          this.active = null;
        }
        browserApis.revokeObjectUrl(objectUrl);
        resolve(played);
      };
      const onEnded = () => finish(true);
      const onError = () => finish(false);

      this.active = { audio, finish };
      audio.addEventListener('ended', onEnded, { once: true });
      audio.addEventListener('error', onError, { once: true });

      try {
        void Promise.resolve(audio.play()).catch(() => finish(false));
      } catch {
        finish(false);
      }
    });
  }

  private releaseActive(played: boolean): void {
    const active = this.active;
    this.active = null;
    if (!active) {
      return;
    }
    try {
      active.audio.pause();
      active.audio.removeAttribute('src');
      active.audio.load();
    } catch {
      // Browser media cleanup is best-effort across test and unsupported runtimes.
    }
    active.finish(played);
  }
}

function resolveBrowserPlaybackApis():
  | {
      Audio: typeof Audio;
      createObjectUrl: (blob: Blob) => string;
      revokeObjectUrl: (url: string) => void;
    }
  | undefined {
  if (
    typeof Audio === 'undefined' ||
    typeof Blob === 'undefined' ||
    typeof URL === 'undefined' ||
    typeof URL.createObjectURL !== 'function' ||
    typeof URL.revokeObjectURL !== 'function'
  ) {
    return undefined;
  }
  return {
    Audio,
    createObjectUrl: blob => URL.createObjectURL(blob),
    revokeObjectUrl: url => URL.revokeObjectURL(url),
  };
}

function decodeBase64(value: string): Uint8Array | null {
  try {
    if (typeof atob === 'function') {
      const binary = atob(value);
      const bytes = new Uint8Array(binary.length);
      for (let index = 0; index < binary.length; index += 1) {
        bytes[index] = binary.charCodeAt(index);
      }
      return bytes;
    }

    const bufferConstructor = (globalThis as typeof globalThis & { Buffer?: BufferConstructorLike })
      .Buffer;
    if (bufferConstructor) {
      return new Uint8Array(bufferConstructor.from(value, 'base64'));
    }
  } catch {
    return null;
  }
  return null;
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  const buffer = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(buffer).set(bytes);
  return buffer;
}

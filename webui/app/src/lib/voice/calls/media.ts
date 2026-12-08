/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An answered call's audio on the surface that answered it
 * (specs/WebUI-PRD.md WCALL-AREQ4; specs/REST-Service/API.md, the media
 * socket `GET /api/v1/voice/calls/{callId}/media?surface=<id>`): the
 * microphone's samples go up as 20 ms frames of 16 kHz mono PCM16, and the
 * talker's 24 kHz PCM16 comes down and plays back to back
 * (lib/voice/pcm-stream.ts).
 *
 * The microphone opens only after the socket does, and it closes with the
 * socket. The socket closing ends the call on the hub (`client_closed`), and
 * here too: `onClosed` is called once, whatever closed it. Muting stops
 * sending frames; the microphone stays open, so unmuting is immediate.
 * Every browser object is a dependency, so the tests run with no network,
 * no microphone and no audio output.
 */

import { createSignal, type Accessor } from 'solid-js';

import { Pcm16Downsampler } from '../pcm-stream';

/**
 * The microphone a call asks for, on Answer and for its capture alike, so the
 * one stream the answer opens is the call's (WCALL-AREQ2: the microphone is
 * asked once). Echo cancellation is explicit, since the talker's voice plays
 * while the microphone is open
 * (https://developer.mozilla.org/docs/Web/API/MediaTrackConstraints/echoCancellation).
 */
export const CALL_AUDIO: MediaTrackConstraints = {
  echoCancellation: true,
  noiseSuppression: true,
  autoGainControl: true,
  channelCount: 1,
};

/** The microphone as the call panel shows it (WCALL-AREQ4: always visible). */
export type CallMediaMicrophone = 'starting' | 'live' | 'muted' | 'unavailable';

/** The part of a `WebSocket` the media uses. */
export interface CallMediaSocket {
  binaryType: string;
  readonly readyState: number;
  send(data: ArrayBufferLike | ArrayBufferView | string): void;
  close(code?: number, reason?: string): void;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
}

export interface CallMediaCapture {
  stop(): unknown;
}

export interface CallMediaPlayer {
  enqueue(pcm16: ArrayBuffer): void;
  stop(): void;
  close(): void;
}

export interface CallMediaDeps {
  openSocket(url: string): CallMediaSocket;
  /**
   * Starts the microphone and calls `onSamples` with each block, at its own
   * rate: from `microphone`, the stream the answer opened, when given.
   */
  startCapture(
    onSamples: (samples: Float32Array, rate: number) => void,
    microphone?: MediaStream,
  ): Promise<CallMediaCapture>;
  createPlayer(): CallMediaPlayer;
}

export interface CallMedia {
  microphone: Accessor<CallMediaMicrophone>;
  /** Frames sent, for the developer view and the tests. */
  framesSent: Accessor<number>;
  mute(): void;
  unmute(): void;
  /** Closes the socket (the call ends on the hub as `client_closed`). */
  close(): void;
}

export interface CallMediaOptions {
  /** The media socket's ws(s) URL. */
  url: string;
  /** Called once when the media ends, with why: the socket closed, or the microphone failed. */
  onClosed?: (why: 'closed' | 'microphone_failed') => void;
  /** The microphone the answer opened, which the capture uses. */
  microphone?: MediaStream;
}

const OPEN = 1;

export function startCallMedia(deps: CallMediaDeps, options: CallMediaOptions): CallMedia {
  const [microphone, setMicrophone] = createSignal<CallMediaMicrophone>('starting');
  const [framesSent, setFramesSent] = createSignal(0);
  let muted = false;
  let closed = false;
  let capture: CallMediaCapture | undefined;
  let player: CallMediaPlayer | undefined;
  let downsampler: Pcm16Downsampler | undefined;

  const socket = deps.openSocket(options.url);
  socket.binaryType = 'arraybuffer';

  const finish = (why: 'closed' | 'microphone_failed') => {
    if (closed) return;
    closed = true;
    try {
      capture?.stop();
    } catch {
      // The capture is gone either way; nothing more to release.
    }
    capture = undefined;
    player?.stop();
    player?.close();
    player = undefined;
    if (microphone() !== 'unavailable') setMicrophone('unavailable');
    if (socket.readyState <= OPEN) socket.close();
    options.onClosed?.(why);
  };

  socket.onopen = () => {
    if (closed) return;
    player = deps.createPlayer();
    deps
      .startCapture((samples, rate) => {
        if (closed || muted || socket.readyState !== OPEN) return;
        downsampler ??= new Pcm16Downsampler(rate);
        for (const frame of downsampler.push(samples)) {
          socket.send(frame);
          setFramesSent(n => n + 1);
        }
      }, options.microphone)
      .then(started => {
        if (closed) {
          started.stop();
          return;
        }
        capture = started;
        setMicrophone(muted ? 'muted' : 'live');
      })
      .catch(() => {
        setMicrophone('unavailable');
        finish('microphone_failed');
      });
  };
  socket.onmessage = event => {
    if (closed) return;
    // Binary frames are the talker's audio; text frames are diagnostics only.
    if (event.data instanceof ArrayBuffer) player?.enqueue(event.data);
  };
  socket.onclose = () => finish('closed');
  socket.onerror = () => finish('closed');

  return {
    microphone,
    framesSent,
    mute() {
      if (closed) return;
      muted = true;
      if (microphone() === 'live') setMicrophone('muted');
    },
    unmute() {
      if (closed) return;
      muted = false;
      if (microphone() === 'muted') setMicrophone('live');
    },
    close: () => finish('closed'),
  };
}

/**
 * The media socket's ws(s) URL from the REST client's http(s) or relative URL
 * (`/api/v1/…`), against the page's own location.
 */
export function mediaSocketUrl(httpUrl: string, location: { href: string }): string {
  const url = new URL(httpUrl, location.href);
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
  return url.toString();
}

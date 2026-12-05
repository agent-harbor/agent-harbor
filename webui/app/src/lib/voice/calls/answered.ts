/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The services of a call this tab answered (specs/WebUI-PRD.md WCALL-AREQ4):
 * its event stream and hang-up (`CallServices`, lib/voice/calls/call.ts) and
 * its media on this surface (lib/voice/calls/media.ts). The production ones
 * come from the REST client and the browser; stories and tests use
 * stand-ins/calls.ts and give no media.
 */

import type { ApiClient } from '@agent-harbor/rest-client';

import { startBrowserVoiceCapture } from '../audio-capture';
import { CALL_OUT_RATE, StreamingPcmPlayer } from '../pcm-stream';
import { CALL_EVENT_NAMES, parseCallEvent, type CallServices } from './call';
import {
  mediaSocketUrl,
  startCallMedia,
  type CallMedia,
  type CallMediaDeps,
  type CallMediaSocket,
} from './media';
import type { Surface } from './rings';

export interface AnsweredCallServices {
  call: CallServices;
  /** Starts the call's media on this surface; absent: no audio (stories, tests). */
  startMedia?: (
    callId: string,
    onClosed: (why: 'closed' | 'microphone_failed') => void,
  ) => CallMedia;
}

/** The REST client's methods an answered call uses. */
export type AnsweredCallApi = Pick<
  ApiClient,
  'voiceCallEventsUrl' | 'voiceCallMediaUrl' | 'hangUpVoiceCall' | 'answerVoiceCallVerdict'
>;

/**
 * A call asks for echo cancellation explicitly, since the talker's voice plays
 * while the microphone is open
 * (https://developer.mozilla.org/docs/Web/API/MediaTrackConstraints/echoCancellation).
 */
const CALL_AUDIO: MediaTrackConstraints = {
  echoCancellation: true,
  noiseSuppression: true,
  autoGainControl: true,
  channelCount: 1,
};

/** The browser's socket, microphone and audio output for a call's media. */
export function browserCallMediaDeps(): CallMediaDeps {
  return {
    openSocket: url => new WebSocket(url) as unknown as CallMediaSocket,
    startCapture: onSamples =>
      startBrowserVoiceCapture({ audio: CALL_AUDIO, bufferSize: 1024, onSamples }),
    createPlayer: () => {
      const context = new AudioContext({ sampleRate: CALL_OUT_RATE });
      const streaming = new StreamingPcmPlayer(context);
      return {
        enqueue: pcm => streaming.enqueue(pcm),
        stop: () => streaming.stop(),
        close: () => void context.close().catch(() => undefined),
      };
    },
  };
}

export interface ApiAnsweredCallOptions {
  /** The `EventSource` constructor; absent, the call's events are not followed. */
  EventSource?: typeof EventSource;
  /** The media's browser objects; absent, the call has no audio here. */
  media?: CallMediaDeps;
  /** The page's location, for the media socket's ws(s) URL. */
  location?: { href: string };
}

/** An answered call's services over the REST client, for `surface`. */
export function createApiAnsweredCallServices(
  api: AnsweredCallApi,
  surface: Surface,
  options: ApiAnsweredCallOptions = {},
): AnsweredCallServices {
  const call: CallServices = {
    subscribeCall(callId, onEvent) {
      const Source = options.EventSource;
      if (!Source) return () => undefined;
      const source = new Source(api.voiceCallEventsUrl(callId));
      let open = true;
      for (const name of CALL_EVENT_NAMES) {
        source.addEventListener(name, event => {
          if (!open) return;
          const frame = parseCallEvent(name, (event as MessageEvent<string>).data);
          if (frame) onEvent(frame);
          // The call is over: stop, rather than let EventSource reconnect.
          if (frame?.event === 'ended') {
            open = false;
            source.close();
          }
        });
      }
      return () => {
        open = false;
        source.close();
      };
    },
    hangUp: callId => api.hangUpVoiceCall(callId),
    answerVerdict: (callId, n, action, text) => api.answerVoiceCallVerdict(callId, n, action, text),
    now: () => Date.now(),
    every(ms, tick) {
      const timer = setInterval(tick, ms);
      return () => clearInterval(timer);
    },
  };
  const media = options.media;
  const location = options.location;
  return {
    call,
    ...(media && location
      ? {
          startMedia: (callId, onClosed) =>
            startCallMedia(media, {
              url: mediaSocketUrl(api.voiceCallMediaUrl(callId, surface.id), location),
              onClosed,
            }),
        }
      : {}),
  };
}

/** This tab's answered-call services: its `EventSource`, socket, microphone and speakers. */
export function createBrowserAnsweredCallServices(
  api: AnsweredCallApi,
  surface: Surface,
): AnsweredCallServices {
  const browser = typeof window !== 'undefined';
  return createApiAnsweredCallServices(api, surface, {
    ...(browser && typeof EventSource !== 'undefined' ? { EventSource } : {}),
    ...(browser && typeof WebSocket !== 'undefined'
      ? { media: browserCallMediaDeps(), location: window.location }
      : {}),
  });
}

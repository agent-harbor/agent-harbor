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
import { createApiShowOnServices, type ShowOnServices } from './show-on';
import {
  CALL_AUDIO,
  mediaSocketUrl,
  startCallMedia,
  type CallMedia,
  type CallMediaDeps,
  type CallMediaSocket,
} from './media';
import type { Surface } from './rings';

export interface AnsweredCallServices {
  call: CallServices;
  /**
   * Starts the call's media on this surface, capturing from `microphone`, the
   * stream the answer opened, when given; absent: no audio (stories, tests).
   */
  startMedia?: (
    callId: string,
    onClosed: (why: 'closed' | 'microphone_failed') => void,
    microphone?: MediaStream,
  ) => CallMedia;
  /** Show on… (WCALL-AREQ9) from this surface; absent: none (stories without it). */
  showOn?: ShowOnServices;
}

/** The REST client's methods an answered call uses. */
export type AnsweredCallApi = Pick<
  ApiClient,
  'voiceCallEventsUrl' | 'voiceCallMediaUrl' | 'hangUpVoiceCall' | 'answerVoiceCallVerdict'
> &
  // Show on…'s two methods; without them a call offers no Show on….
  Partial<Pick<ApiClient, 'listVoiceSurfaces' | 'showVoiceCallOn'>>;

/** The browser's socket, microphone and audio output for a call's media. */
export function browserCallMediaDeps(): CallMediaDeps {
  return {
    openSocket: url => new WebSocket(url) as unknown as CallMediaSocket,
    startCapture: (onSamples, microphone) =>
      startBrowserVoiceCapture({
        audio: CALL_AUDIO,
        bufferSize: 1024,
        onSamples,
        ...(microphone ? { stream: microphone } : {}),
      }),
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
    // The revision only when the VM names one, so an answer without one is
    // sent exactly as before revisions existed.
    answerVerdict: (callId, n, action, text, revision) =>
      revision === undefined
        ? api.answerVoiceCallVerdict(callId, n, action, text)
        : api.answerVoiceCallVerdict(callId, n, action, text, revision),
    now: () => Date.now(),
    every(ms, tick) {
      const timer = setInterval(tick, ms);
      return () => clearInterval(timer);
    },
  };
  const media = options.media;
  const location = options.location;
  // A client with Show on…'s two methods offers it (`in`: they are the class's methods).
  const showOnApi =
    'listVoiceSurfaces' in api && 'showVoiceCallOn' in api
      ? (api as Pick<ApiClient, 'listVoiceSurfaces' | 'showVoiceCallOn'>)
      : undefined;
  return {
    call,
    ...(showOnApi ? { showOn: createApiShowOnServices(showOnApi, surface.id) } : {}),
    ...(media && location
      ? {
          startMedia: (callId, onClosed, microphone) =>
            startCallMedia(media, {
              url: mediaSocketUrl(api.voiceCallMediaUrl(callId, surface.id), location),
              onClosed,
              ...(microphone ? { microphone } : {}),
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

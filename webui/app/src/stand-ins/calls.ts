/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The calls' stand-in (WTA-AREQ10): the ring stream and the responses of
 * lib/voice/calls/rings.ts, scripted, for stories and tests. Nothing here
 * reaches the network or a microphone: the ring stream is a list of frames a
 * story starts with (and may emit later), a response comes out as the story
 * says, and the microphone answers as the story says without opening one.
 *
 * Never imported by production code (architecture/stand-in-imports.test.ts).
 */

import type {
  CallsServices,
  RespondResult,
  Ring,
  RingEvent,
  RingResponse,
  Surface,
} from '~/lib/voice/calls/rings';

/** An urgent call, as the hub lists it. */
export const STORY_URGENT_RING: Ring = {
  ringId: 'urgent-call-1',
  kind: 'urgent_call',
  title: 'A force-push to dev is about to run',
  situation:
    'The fes-m13 session scheduled a force-push to dev for 12:10 to drop two reverted commits.',
  reason: 'irreversible_soon',
  urgency: 'critical',
  whyNow: 'It runs in ten minutes and cannot be undone.',
  firstQuestion: 'Stop it, or let it run?',
  ringEndsAt: '2026-11-27T12:00:45Z',
  engineReady: true,
  openingReady: true,
};

/** A call request, as the hub lists it. */
export const STORY_CALL_REQUEST_RING: Ring = {
  ringId: 'call-request-1',
  kind: 'call_request',
  title: 'The fes-m13 landing failed twice',
  situation:
    'The same browser test failed on both landings; the session can retry or hold the branch.',
  whoAsks: 'the Manager',
  firstQuestion: 'Retry once more, or hold the branch until the test is fixed?',
  ringEndsAt: '2026-11-27T12:00:50Z',
  engineReady: true,
  openingReady: false,
};

export const STORY_SURFACE: Surface = { id: 'story-tab', label: 'Firefox on Linux' };

export interface StandInCallsOptions {
  /** What rings when the page opens. */
  rings?: Ring[];
  /** Frames sent right after the start (a ring answered elsewhere, missed …). */
  then?: RingEvent[];
  /** How a response from this surface comes out. Default: it wins. */
  respond?: (ring: Ring, response: RingResponse) => RespondResult;
  /** What the microphone answers. Default: granted. */
  microphone?: 'granted' | 'denied' | 'unavailable';
  /** Whether the page is a secure context. Default: yes. */
  secureContext?: boolean;
  /** Whether notices stay (stories) or leave at once (tests). Default: stay. */
  noticesStay?: boolean;
}

export interface StandInCalls {
  services: CallsServices;
  /** Sends a ring stream frame to the subscriber. */
  emit: (event: RingEvent) => void;
  /** What the stand-in was asked, in order. */
  log: string[];
}

export function createStandInCalls(options: StandInCallsOptions = {}): StandInCalls {
  const log: string[] = [];
  let listener: ((event: RingEvent) => void) | undefined;
  const emit = (event: RingEvent) => listener?.(event);
  return {
    log,
    emit,
    services: {
      surface: STORY_SURFACE,
      secureContext: options.secureContext ?? true,
      subscribeRings(onEvent) {
        listener = onEvent;
        for (const ring of options.rings ?? []) onEvent({ event: 'ring_started', ring });
        for (const frame of options.then ?? []) onEvent(frame);
        return () => {
          listener = undefined;
        };
      },
      async respond(ring, response) {
        log.push(`respond ${ring.ringId} ${response}`);
        if (options.respond) return options.respond(ring, response);
        return response === 'answer'
          ? { won: true, outcome: 'answered', callId: `call-for-${ring.ringId}` }
          : {
              won: true,
              outcome:
                response === 'decline' ? 'declined' : response === 'later' ? 'later' : 'text_me',
            };
      },
      async requestMicrophone() {
        log.push('microphone');
        const answer = options.microphone ?? 'granted';
        if (answer === 'granted') {
          return {
            granted: true,
            release: () => {
              log.push('release');
            },
          };
        }
        return { granted: false, reason: answer };
      },
      wait: ms => (options.noticesStay === false ? Promise.resolve() : new Promise(() => void ms)),
    },
  };
}

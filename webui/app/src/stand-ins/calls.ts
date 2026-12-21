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

import {
  createRingsVM,
  type AnsweredCall,
  type CallsServices,
  type RespondResult,
  type Ring,
  type RingEvent,
  type RingResponse,
  type Surface,
} from '~/lib/voice/calls/rings';
import type { CallEvent, CallServices, CallVerdict } from '~/lib/voice/calls/call';
import {
  VoiceCallVerdictRewritten,
  type VoiceCallRecord,
  type VoiceUrgentMark,
} from '@agent-harbor/rest-client';
import type { CallsPageServices } from '~/pages/calls/calls-page-vm';
import type { CallPageServices } from '~/pages/calls/call-page-vm';
import { createCallVM } from '~/lib/voice/calls/call';
import { createFixtureHomeApi } from './home';
import { createStandInWorkspaceSidebarServices } from './sidebar';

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

// ---------------------------------------------------------------------------
// An answered call (lib/voice/calls/call.ts): its event stream, scripted.
// ---------------------------------------------------------------------------

/** A call in progress, as the hub would replay it on connect: the opening,
 * one question with the assistant's finding, a read-back and a decision. */
export const STORY_CALL_EVENTS: CallEvent[] = [
  { event: 'state', state: 'speaking' },
  {
    event: 'transcript',
    role: 'assistant',
    turn: 0,
    text: 'The fes-m13 landing failed twice on the same browser test. Retry once more, or hold the branch?',
  },
  { event: 'timing', turn: 0, what: 'first_audio', secs: 0.42, prepared: true },
  { event: 'state', state: 'listening' },
  {
    event: 'transcript',
    role: 'user',
    turn: 1,
    text: 'Which test was it, and did it fail on dev too?',
  },
  {
    event: 'assistant',
    turn: 1,
    state: 'asked',
    question: 'Which test failed on both landings, and does it fail on dev?',
  },
  {
    event: 'transcript',
    role: 'assistant',
    turn: 1,
    text: 'Let me check that while we talk. It was the file-upload test.',
  },
  {
    event: 'assistant',
    turn: 1,
    state: 'finding',
    text: 'upload_dialog.spec.ts timed out on both landings; it passed on dev three times today.',
    secs: 6.8,
  },
  { event: 'timing', turn: 1, what: 'reply', secs: 1.1 },
  { event: 'readback', turn: 2, text: 'Hold the branch until upload_dialog.spec.ts is fixed.' },
  {
    event: 'decision',
    turn: 2,
    text: 'Hold the branch until upload_dialog.spec.ts is fixed.',
    source: 'readback',
  },
  { event: 'state', state: 'listening' },
];

export interface StandInCallOptions {
  /** The frames the stream replays on connect. Default: STORY_CALL_EVENTS. */
  events?: CallEvent[];
  /** Seconds since the answer the clock shows. Default: 247 (4:07). */
  elapsedSecs?: number;
  /** Whether a hang-up fails. Default: it succeeds and the stream ends the call. */
  hangUpFails?: boolean;
  /** Whether a verdict's answer is refused. Default: the hub keeps it and says so on the stream. */
  verdictAnswerFails?: boolean;
  /**
   * The verdict as the engine rewrote it after it was shown: a confirm is
   * refused as the hub refuses a stale revision, carrying this verdict.
   */
  verdictRewrittenTo?: CallVerdict;
}

export interface StandInCall {
  services: CallServices;
  /** Sends a frame to the call's subscriber. */
  emit: (event: CallEvent) => void;
  /** Advances the clock by `secs` and ticks it. */
  advance: (secs: number) => void;
  /** What the stand-in was asked, in order. */
  log: string[];
}

/** The answer's time for stand-in calls; the clock starts `elapsedSecs` after it. */
export const STORY_ANSWERED_AT = Date.UTC(2026, 10, 30, 10, 0, 0);

export function createStandInCall(options: StandInCallOptions = {}): StandInCall {
  const log: string[] = [];
  let listener: ((event: CallEvent) => void) | undefined;
  let now = STORY_ANSWERED_AT + (options.elapsedSecs ?? 247) * 1000;
  const ticks = new Set<() => void>();
  // The verdicts the stream has carried, as the hub keeps them.
  const verdicts = new Map<number | null, CallVerdict>();
  const emit = (event: CallEvent) => {
    if (event.event === 'verdict') {
      const { event: _e, ...verdict } = event;
      verdicts.set(verdict.n, verdict);
    }
    listener?.(event);
  };
  return {
    log,
    emit,
    advance(secs) {
      now += secs * 1000;
      for (const tick of ticks) tick();
    },
    services: {
      subscribeCall(callId, onEvent) {
        log.push(`subscribe ${callId}`);
        listener = onEvent;
        for (const frame of options.events ?? STORY_CALL_EVENTS) emit(frame);
        return () => {
          listener = undefined;
        };
      },
      async hangUp(callId) {
        log.push(`hangup ${callId}`);
        if (options.hangUpFails) throw new Error('The hub did not answer.');
        emit({ event: 'ended', reason: 'user_requested' });
      },
      async answerVerdict(callId, n, action, text, revision) {
        log.push(
          `verdict ${callId} ${n} ${action}${text === undefined ? '' : ' edited'}${
            revision === undefined ? '' : `@${revision}`
          }`,
        );
        if (options.verdictAnswerFails) throw new Error('The hub did not answer.');
        if (options.verdictRewrittenTo && action === 'confirm') {
          throw new VoiceCallVerdictRewritten(
            'the verdict was rewritten after it was shown',
            options.verdictRewrittenTo,
          );
        }
        const kept = verdicts.get(n) ?? { n, state: 'to_confirm' };
        const decided: CallVerdict = {
          ...kept,
          state: action === 'confirm' ? 'confirmed' : 'discarded',
          ...(action === 'confirm' && text !== undefined ? { text } : {}),
        };
        emit({ event: 'verdict', ...decided });
        return decided;
      },
      now: () => now,
      every(_ms, tick) {
        ticks.add(tick);
        return () => void ticks.delete(tick);
      },
    },
  };
}

/**
 * The call history's records (WCALL-AREQ7), as `GET /api/v1/voice/call-records`
 * lists them: an answered urgent call to mark, an urgent call marked not
 * urgent, a declined urgent call, an answered call request with its verdict
 * to confirm, and an unanswered one.
 */
export const STORY_CALL_RECORDS: VoiceCallRecord[] = [
  {
    recordId: 'urgent-answered',
    kind: 'urgent_call',
    title: 'A force-push to dev',
    callId: 'call-1',
    outcome: 'answered',
    answeredOn: 'Firefox on Linux',
    endReason: 'user_requested',
    decisions: [{ option: 'stop' }],
    verdicts: [
      {
        n: 1,
        state: 'confirmed',
        text: '# Verdict\n\nHold the force-push until the session reruns its checks.\n',
        confidence: { level: 'low', turns: [1, 3] },
      },
    ],
    transcript: [
      { role: 'assistant', turn: 0, text: 'This is Harbor. A session is about to force-push dev.' },
      { role: 'user', turn: 1, text: 'Stop it for now.' },
      { role: 'assistant', turn: 2, text: 'Stopped. Shall it rerun its checks first?' },
      { role: 'user', turn: 3, text: 'Yes, then ask me again.' },
    ],
    brief:
      '# Call brief: A force-push to dev\n\nThe session plans to force-push dev in ten minutes.\n',
    rangAt: '2026-12-10T09:40:00Z',
    answeredAt: '2026-12-10T09:40:12Z',
    endedAt: '2026-12-10T09:44:42Z',
    situation: 'A session is about to force-push dev.',
    reason: 'irreversible_soon',
    urgency: 'critical',
    whyNow: 'It starts in ten minutes.',
  },
  {
    recordId: 'urgent-marked',
    kind: 'urgent_call',
    title: 'The release build failed',
    callId: 'call-2',
    outcome: 'answered',
    answeredOn: 'Phone',
    endReason: 'user_requested',
    decisions: [],
    verdicts: [{ n: 1, state: 'discarded' }],
    transcript: [],
    rangAt: '2026-12-09T17:05:00Z',
    answeredAt: '2026-12-09T17:05:20Z',
    endedAt: '2026-12-09T17:07:00Z',
    situation: 'The release build failed on the signing step.',
    reason: 'blocked_release',
    urgency: 'high',
    whyNow: 'The release window closes at six.',
    urgentMark: 'no',
  },
  {
    recordId: 'urgent-declined',
    kind: 'urgent_call',
    title: 'A cost spike on the GPU fleet',
    outcome: 'declined',
    answeredOn: 'Phone',
    decisions: [],
    verdicts: [],
    transcript: [],
    rangAt: '2026-12-09T08:10:00Z',
    endedAt: '2026-12-09T08:10:09Z',
    situation: 'Spend is three times the daily budget.',
    reason: 'cost_runaway',
    urgency: 'high',
    whyNow: 'It doubles every hour.',
  },
  {
    recordId: 'request-answered',
    kind: 'call_request',
    title: 'Which branch to promote',
    callId: 'call-3',
    outcome: 'answered',
    answeredOn: 'Firefox on Linux',
    endReason: 'user_requested',
    decisions: [{ option: 'promote agents' }, { option: 'hold stable' }],
    verdicts: [
      {
        n: 1,
        state: 'to_confirm',
        text: '# Verdict\n\nPromote agents to dev today; hold stable until the soak ends.\n\n## Conditions and follow-ups\n\n- The release manager reruns the soak on Friday.\n',
        confidence: { level: 'high', turns: [1] },
      },
    ],
    transcript: [
      { role: 'assistant', turn: 0, text: 'Two branches are ready. Which should I promote?' },
      { role: 'user', turn: 1, text: 'Agents to dev today. Stable waits for the soak.' },
      { role: 'assistant', turn: 2, text: 'Agents today, stable after the soak. Anything else?' },
      { role: 'user', turn: 3, text: 'No, that is all.' },
    ],
    rangAt: '2026-12-10T07:30:00Z',
    answeredAt: '2026-12-10T07:31:00Z',
    endedAt: '2026-12-10T07:43:20Z',
    situation: 'Two branches are ready to promote.',
  },
  {
    recordId: 'request-unanswered',
    kind: 'call_request',
    title: 'The weekly review',
    outcome: 'unanswered',
    decisions: [],
    verdicts: [],
    transcript: [],
    rangAt: '2026-12-08T15:00:00Z',
    endedAt: '2026-12-08T15:00:45Z',
    situation: 'Five items wait for a decision.',
  },
];

/** The `/calls` page's services over {@link STORY_CALL_RECORDS}, for stories and tests. */
export function createStandInCallsPageServices(
  options: {
    records?: VoiceCallRecord[];
    /** The list fails, as an unreachable hub. */
    listFails?: boolean;
    /** Each mark fails. */
    markFails?: boolean;
    navigate?: CallsPageServices['navigate'];
    marks?: Array<[string, VoiceUrgentMark]>;
  } = {},
): CallsPageServices {
  const navigate: CallsPageServices['navigate'] = options.navigate ?? (() => undefined);
  return {
    records: {
      list: () =>
        options.listFails
          ? Promise.reject(new Error('the hub is unreachable'))
          : Promise.resolve(options.records ?? STORY_CALL_RECORDS),
      mark: (id, mark) => {
        options.marks?.push([id, mark]);
        return options.markFails ? Promise.reject(new Error('refused')) : Promise.resolve();
      },
    },
    navigate,
    sidebar: createStandInWorkspaceSidebarServices({
      tree: createFixtureHomeApi(),
      navigate: path => navigate(path),
      pollMs: 0,
    }),
  };
}

/**
 * The `/calls/{id}` page's services over the stand-ins, for stories and tests:
 * the shell's calls (the rings that ring, and the call this tab answered, if
 * any) and the hub's records, which `records` may change between reads. A
 * verdict answered through them reads back decided, as the hub keeps it;
 * `answers` collects each answer as `<callId> <n> <action>[ edited]`.
 */
export function createStandInCallPageServices(
  options: {
    rings?: Ring[];
    /** This tab answered this ring: the shell holds its call. */
    answered?: Ring;
    records?: () => VoiceCallRecord[];
    listFails?: boolean;
    pollMs?: number;
    answers?: string[];
    /** Each answer is refused, as for a call the hub forgot. */
    answerFails?: boolean;
    /**
     * The engine rewrites each verdict to this text after the page read it: a
     * confirm is refused as stale, and the records then show the new text.
     */
    answerRewrittenTo?: string;
  } = {},
): CallPageServices {
  // The verdicts answered so far, by `<callId>/<n>`: their state now.
  const decided = new Map<string, string>();
  // The verdicts the engine rewrote, by `<callId>/<n>`: their text now.
  const rewritten = new Map<string, string>();
  const withDecided = (records: VoiceCallRecord[]): VoiceCallRecord[] =>
    records.map(record => ({
      ...record,
      verdicts: record.verdicts.map(verdict => {
        const key = `${record.callId}/${verdict.n}`;
        const text = rewritten.get(key);
        const now = text === undefined ? verdict : { ...verdict, text, revision: 2 };
        const state = decided.get(key);
        return state ? { ...now, state } : now;
      }),
    }));
  const rings = createRingsVM(createStandInCalls({ rings: options.rings ?? [] }).services);
  const answered: AnsweredCall | undefined = options.answered
    ? { ring: options.answered, callId: 'call-1', releaseMicrophone: () => undefined }
    : undefined;
  const call = answered
    ? createCallVM(createStandInCall().services, {
        callId: answered.callId,
        title: answered.ring.title,
        answeredAt: STORY_ANSWERED_AT,
      })
    : undefined;
  return {
    shell: { rings, answered: () => answered, call: () => call },
    records: {
      list: () =>
        options.listFails
          ? Promise.reject(new Error('the hub is unreachable'))
          : Promise.resolve(withDecided(options.records ? options.records() : STORY_CALL_RECORDS)),
    },
    verdicts: {
      answer: (callId, n, action, text, revision) => {
        options.answers?.push(
          `${callId} ${n} ${action}${text === undefined ? '' : ' edited'}${
            revision === undefined ? '' : `@${revision}`
          }`,
        );
        if (options.answerFails) return Promise.reject(new Error('no such call'));
        const rewrite = options.answerRewrittenTo;
        if (rewrite !== undefined && action === 'confirm') {
          rewritten.set(`${callId}/${n}`, rewrite);
          return Promise.reject(
            new VoiceCallVerdictRewritten('the verdict was rewritten after it was shown', {
              n,
              state: 'to_confirm',
              text: rewrite,
              revision: 2,
            }),
          );
        }
        decided.set(`${callId}/${n}`, action === 'confirm' ? 'confirmed' : 'discarded');
        return Promise.resolve();
      },
    },
    pollMs: options.pollMs ?? 3_600_000,
  };
}

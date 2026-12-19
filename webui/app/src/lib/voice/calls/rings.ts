/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The rings of the user: the call requests and urgent calls that ring every
 * open page until the first response ends them everywhere
 * (specs/WebUI-PRD.md § Incoming Calls, WCALL-AREQ1–3;
 * specs/REST-Service/API.md § Voice Input, TTS, and Calls).
 *
 * `createRingsVM` keeps what rings from the hub's ring stream and carries out
 * a response. For an answer, WCALL-AREQ3's order holds: the microphone is
 * asked for first, from the user's click or key, and the ring is answered
 * only once it is granted. So a denied microphone leaves the ring ringing,
 * and a ring answered elsewhere opens no microphone here (the one granted is
 * released at once). Everything it talks to is a service (`CallsServices`),
 * so stories and tests drive it from a stand-in, never the network.
 */

import { batch, createSignal, type Accessor } from 'solid-js';

import type {
  VoiceInboxModeStart,
  VoiceRing,
  VoiceRingEvent,
  VoiceRingKind,
  VoiceRingOutcome,
  VoiceRingRespondResult,
  VoiceRingResponse,
  VoiceSurface,
} from '@agent-harbor/rest-client';

/** The surface that gives a response: this browser tab, the app, a phone. */
export type Surface = VoiceSurface;
export type RingKind = VoiceRingKind;
/** A ringing call, as `GET /api/v1/voice/rings` lists it. */
export type Ring = VoiceRing;
export type RingOutcome = VoiceRingOutcome;
export type RingResponse = VoiceRingResponse;
/** A frame of `GET /api/v1/voice/rings/events`. */
export type RingEvent = VoiceRingEvent;

/** What a response came to: won, or lost to an earlier response. */
export type RespondResult = VoiceRingRespondResult;

/** The microphone, when asked for on Answer. */
export type MicrophoneResult =
  | {
      granted: true;
      release: () => void;
      /** The stream, which the call captures from (absent in stand-ins). */
      stream?: MediaStream;
    }
  | { granted: false; reason: 'denied' | 'unavailable' };

export interface CallsServices {
  /** This tab's surface (Settings → Calls names it). */
  surface: Surface;
  /** Whether the page is a secure context (getUserMedia needs one). */
  secureContext: boolean;
  /** Subscribes to the ring stream; returns the unsubscribe. */
  subscribeRings(onEvent: (event: RingEvent) => void): () => void;
  /** Gives a response to a ring. */
  respond(ring: Ring, response: RingResponse, laterUntil?: string): Promise<RespondResult>;
  /** Asks for the microphone, from the user's action. */
  requestMicrophone(): Promise<MicrophoneResult>;
  /** Turns the inbox voice mode on for `surface` (WCALL-AREQ6); absent, the
   * toggle is not offered. */
  startInboxMode?(surface: Surface): Promise<VoiceInboxModeStart>;
  /** Turns it off: the ended call's id, or `undefined` when it was off. */
  stopInboxMode?(): Promise<string | undefined>;
  /** Waits `ms`; stand-ins and tests make it instant. */
  wait(ms: number): Promise<void>;
}

/** What a ring shows besides itself. */
export type RingNotice =
  | { kind: 'answered_elsewhere'; by: string }
  | { kind: 'missed' }
  | { kind: 'microphone_blocked'; reason: 'denied' | 'unavailable' }
  | { kind: 'failed'; message: string };

/** A ring on screen: the ring, and its notice when it has one. */
export interface ShownRing {
  ring: Ring;
  notice?: RingNotice | undefined;
  /** A response from this surface is in flight. */
  busy: boolean;
}

/** An answer this surface won: the call it opened. */
export interface AnsweredCall {
  ring: Ring;
  callId: string;
  /** The microphone granted for the call; the call releases it. */
  releaseMicrophone: () => void;
  /** Its stream, which the call captures from, so it is opened once. */
  microphone?: MediaStream;
  /** The inbox voice mode's call ("Inbox by voice", WCALL-AREQ6), which never rang. */
  inbox?: true;
}

/** Whether a shown ring still rings: no notice, or one that leaves it ringing
 * (a blocked microphone or a failed response keeps Later and Text me). */
export function stillRinging(item: ShownRing): boolean {
  return (
    item.notice === undefined ||
    item.notice.kind === 'microphone_blocked' ||
    item.notice.kind === 'failed'
  );
}

/** How long "Missed call" and "Answered on …" stay before the ring leaves. */
export const NOTICE_MS = 5_000;

/** The Later menu (WCALL-AREQ1): offsets from now, and tomorrow morning. */
export type LaterChoice = '15m' | '1h' | 'tomorrow_morning';

/** When a Later choice ends, from `now`. Tomorrow morning is 09:00 local. */
export function laterUntil(choice: LaterChoice, now: Date): string {
  if (choice === '15m') return new Date(now.getTime() + 15 * 60_000).toISOString();
  if (choice === '1h') return new Date(now.getTime() + 60 * 60_000).toISOString();
  const morning = new Date(now);
  morning.setDate(morning.getDate() + 1);
  morning.setHours(9, 0, 0, 0);
  return morning.toISOString();
}

export interface RingsVM {
  /** What rings and what just ended with a notice, oldest end first. */
  shown: Accessor<ShownRing[]>;
  /** Whether anything rings now (the title and the tone follow it). */
  ringing: Accessor<boolean>;
  secureContext: boolean;
  answer(ringId: string): Promise<void>;
  decline(ringId: string): Promise<void>;
  later(ringId: string, choice: LaterChoice): Promise<void>;
  textMe(ringId: string): Promise<void>;
  /** Stops following the ring stream. */
  dispose(): void;
}

export interface RingsVMOptions {
  /** Called with the call an answer from this surface opened. */
  onAnswered?: (call: AnsweredCall) => void;
  /**
   * Called with a call Show on… sent to this surface (WCALL-AREQ9): the
   * shell opens it as the companion display. A call shown on another surface
   * is not this tab's.
   */
  onDisplay?: (call: { callId: string; title: string }) => void;
  /** The current time; tests fix it. */
  now?: () => Date;
}

export function createRingsVM(services: CallsServices, options: RingsVMOptions = {}): RingsVM {
  const now = options.now ?? (() => new Date());
  const [shown, setShown] = createSignal<ShownRing[]>([]);

  const update = (ringId: string, change: (item: ShownRing) => ShownRing | undefined) =>
    setShown(items =>
      items.flatMap(item => {
        if (item.ring.ringId !== ringId) return [item];
        const next = change(item);
        return next ? [next] : [];
      }),
    );
  const find = (ringId: string) => shown().find(item => item.ring.ringId === ringId);
  const remove = (ringId: string) => update(ringId, () => undefined);
  /** Shows a notice on the ring, then removes it after NOTICE_MS. */
  const noticeThenLeave = (ringId: string, notice: RingNotice) => {
    update(ringId, item => ({ ...item, notice, busy: false }));
    void services.wait(NOTICE_MS).then(() => {
      if (find(ringId)?.notice === notice) remove(ringId);
    });
  };

  const unsubscribe = services.subscribeRings(frame => {
    if (frame.event === 'ring_started' || frame.event === 'ring_updated') {
      const existing = find(frame.ring.ringId);
      if (existing) {
        update(frame.ring.ringId, item => ({ ...item, ring: frame.ring }));
      } else if (frame.event === 'ring_started') {
        setShown(items =>
          [...items, { ring: frame.ring, busy: false }].sort((a, b) =>
            a.ring.ringEndsAt.localeCompare(b.ring.ringEndsAt),
          ),
        );
      }
      return;
    }
    if (frame.event === 'display') {
      if (frame.surface === services.surface.id) {
        options.onDisplay?.({ callId: frame.callId, title: frame.title });
      }
      return;
    }
    const item = find(frame.ringId);
    if (!item) return;
    if (item.busy) return; // this surface's own response settles it
    if (frame.outcome === 'unanswered') {
      noticeThenLeave(frame.ringId, { kind: 'missed' });
    } else if (frame.outcome === 'answered' && frame.by && frame.by.id !== services.surface.id) {
      noticeThenLeave(frame.ringId, { kind: 'answered_elsewhere', by: frame.by.label });
    } else {
      remove(frame.ringId);
    }
  });

  const settle = (ringId: string, result: RespondResult) => {
    if (result.won) {
      remove(ringId);
      return;
    }
    if (result.outcome === 'answered' && result.by && result.by.id !== services.surface.id) {
      noticeThenLeave(ringId, { kind: 'answered_elsewhere', by: result.by.label });
    } else if (result.outcome === 'unanswered') {
      noticeThenLeave(ringId, { kind: 'missed' });
    } else {
      remove(ringId);
    }
  };

  const respond = async (ringId: string, response: RingResponse, until?: string) => {
    const item = find(ringId);
    if (!item || item.busy) return;
    update(ringId, current => ({ ...current, busy: true, notice: undefined }));
    try {
      settle(ringId, await services.respond(item.ring, response, until));
    } catch (error) {
      update(ringId, current => ({
        ...current,
        busy: false,
        notice: { kind: 'failed', message: error instanceof Error ? error.message : String(error) },
      }));
    }
  };

  return {
    shown,
    ringing: () => shown().some(item => stillRinging(item)),
    secureContext: services.secureContext,
    async answer(ringId) {
      const item = find(ringId);
      if (!item || item.busy || !services.secureContext) return;
      update(ringId, current => ({ ...current, busy: true, notice: undefined }));
      // The microphone first: the ring is answered only once it is granted.
      const microphone = await services.requestMicrophone();
      if (!microphone.granted) {
        update(ringId, current => ({
          ...current,
          busy: false,
          notice: { kind: 'microphone_blocked', reason: microphone.reason },
        }));
        return;
      }
      let result: RespondResult;
      try {
        result = await services.respond(item.ring, 'answer');
      } catch (error) {
        microphone.release();
        update(ringId, current => ({
          ...current,
          busy: false,
          notice: {
            kind: 'failed',
            message: error instanceof Error ? error.message : String(error),
          },
        }));
        return;
      }
      if (result.won && result.callId) {
        batch(() => remove(ringId));
        options.onAnswered?.({
          ring: item.ring,
          callId: result.callId,
          releaseMicrophone: microphone.release,
          ...(microphone.stream ? { microphone: microphone.stream } : {}),
        });
        return;
      }
      // Lost the race (or no call opened): nothing is captured here.
      microphone.release();
      settle(ringId, result);
    },
    decline: ringId => respond(ringId, 'decline'),
    later: (ringId, choice) => respond(ringId, 'later', laterUntil(choice, now())),
    async textMe(ringId) {
      if (find(ringId)?.ring.kind !== 'urgent_call') return;
      await respond(ringId, 'text_me');
    },
    dispose: unsubscribe,
  };
}

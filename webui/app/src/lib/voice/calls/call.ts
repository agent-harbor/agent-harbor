/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An answered call, as the call panel and the call bar show it
 * (specs/WebUI-PRD.md § Incoming Calls, WCALL-AREQ4): the call's state, the
 * spoken transcript kept apart from the thinking assistant's activity, the
 * per-turn timings, the decisions, the verdicts, how it ended, and the time
 * since the answer.
 *
 * The hub sends the call's events on `GET /api/v1/voice/calls/{callId}/events`
 * (specs/REST-Service/API.md § Voice Input, TTS, and Calls), replaying the
 * call so far on connect. `parseCallEvent` reads one frame, checked: a frame
 * that is not a call event is dropped rather than shown half-understood.
 * `createCallVM` folds the frames into what the panel shows. Everything it
 * talks to is a service (`CallServices`), so stories and tests drive it from
 * a stand-in, never the network.
 */

import { createSignal, onCleanup, type Accessor } from 'solid-js';

import { VoiceCallVerdictRewritten } from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

/** The call states of Voice-Channel.md, as the engine names them. */
export type CallState =
  | 'connecting'
  | 'listening'
  | 'user_speaking'
  | 'thinking'
  | 'speaking'
  | 'interrupted'
  | 'reconnecting'
  | 'ended'
  | 'error';

/** One spoken line: the user's, or the talker's. */
export interface CallTranscriptLine {
  role: 'user' | 'assistant';
  turn: number;
  text: string;
  /** The talker was cut off by the user. */
  interrupted?: boolean | undefined;
}

/** What the thinking assistant did on one turn. */
export interface CallAssistantRow {
  turn: number;
  /** Asked; then a finding, nothing, dropped (superseded), failed, or reported to the talker. */
  state: 'asked' | 'finding' | 'nothing' | 'dropped' | 'failed' | 'reported';
  question?: string | undefined;
  text?: string | undefined;
  secs?: number | undefined;
}

/** A per-turn latency. `first_audio` is the hub's own measure (API.md). */
export interface CallTiming {
  turn: number;
  what: string;
  secs: number;
  /** For `first_audio`: whether the opening was prepared. */
  prepared?: boolean | undefined;
}

export interface CallDecision {
  turn: number;
  text: string;
  /** Who made it: the thinking assistant, or a yes to the talker's read-back. */
  source?: string | undefined;
}

export interface CallReadback {
  turn: number;
  text: string;
}

export interface CallVerdict {
  /**
   * Its number: the item's in an inbox voice mode call, 1 for a call's one
   * verdict (the hub's numbering; null where an older stream left it so).
   */
  n: number | null;
  /** `to_confirm`, `confirmed`, `discarded`, `delegated` or `failed` (API.md). */
  state: string;
  text?: string | undefined;
  /** Why the engine could not write it (`failed`). */
  error?: string | undefined;
  /** The assistant's confidence: `high`, `medium` or `low`. */
  confidence?: string | undefined;
  /** The turns the confidence cites (WCALL-AREQ5). */
  confidenceTurns?: number[] | undefined;
  /** Its text's revision, which a confirm names (API.md `POST …/verdicts/{n}`). */
  revision?: number | undefined;
}

/**
 * Why a confirm was not taken when the engine rewrote the verdict after the
 * user read it: the verdict now shows its new text, to read and confirm again.
 */
export function verdictRewrittenText(): string {
  return format(t`The verdict changed after you read it. Read it again, then confirm.`);
}

/** The verdict event's confidence: `{level, turns}` as the hub sends it, or
 * a bare level (stories, older streams). */
function confidenceOf(value: unknown): { level?: string; turns?: number[] } {
  const levels = ['high', 'medium', 'low'];
  if (typeof value === 'string') return levels.includes(value) ? { level: value } : {};
  if (typeof value !== 'object' || value === null) return {};
  const record = value as Record<string, unknown>;
  const level = record['level'];
  if (typeof level !== 'string' || !levels.includes(level)) return {};
  const turns = Array.isArray(record['turns'])
    ? record['turns'].filter((turn): turn is number => Number.isInteger(turn))
    : [];
  return turns.length > 0 ? { level, turns } : { level };
}

/** What the user does with a verdict (WCALL-AREQ5). */
export type CallVerdictAction = 'confirm' | 'discard';

/**
 * The item an inbox voice mode call is on (specs/Voice-Channel.md § The Inbox
 * Voice Mode; WCALL-AREQ6's "Item 1 of N"), as the engine announces it: `n`
 * of `of`, 1-based.
 */
export interface CallItem {
  n: number;
  of: number;
  title: string;
}

/** "Item k of N: <title>", as the panel and the bar show an inbox call's item. */
export function callItemLabel(item: CallItem): string {
  const { n, of, title } = item;
  return format(
    t({
      comment: 'n of total: the item’s place in the inbox voice mode call; title: the item’s title',
    })`Item ${n} of ${of}: ${title}`,
  );
}

/** A frame of the call's event stream, read and checked. */
export type CallEvent =
  | { event: 'state'; state: CallState }
  | ({ event: 'transcript' } & CallTranscriptLine)
  | ({ event: 'assistant' } & CallAssistantRow)
  | ({ event: 'timing' } & CallTiming)
  | ({ event: 'readback' } & CallReadback)
  | ({ event: 'decision' } & CallDecision)
  | ({ event: 'verdict' } & CallVerdict)
  | ({ event: 'item' } & CallItem)
  | { event: 'ended'; reason: string };

const STATES: readonly string[] = [
  'connecting',
  'listening',
  'user_speaking',
  'thinking',
  'speaking',
  'interrupted',
  'reconnecting',
  'ended',
  'error',
];
/**
 * The call engine's own state names (PoC/voice-mode/conductor/call_mode.py), which the hub
 * relays as they are, mapped onto Voice-Channel.md's states: `connected` (the call is up,
 * waiting for the user) shows as listening.
 */
const ENGINE_STATES: Record<string, CallState> = {
  connected: 'listening',
  'user-speaking': 'user_speaking',
  'assistant-speaking': 'speaking',
};
const ASSISTANT_STATES: readonly string[] = [
  'asked',
  'finding',
  'nothing',
  'dropped',
  'failed',
  'reported',
];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
const text = (value: unknown) => (typeof value === 'string' ? value : undefined);
const num = (value: unknown) =>
  typeof value === 'number' && Number.isFinite(value) ? value : undefined;

/**
 * Reads one frame of the call's event stream from its SSE event name and
 * data, or `null` for a frame that is not a call event (an unknown name,
 * data that is not JSON, or a frame missing what the panel needs). Events
 * the panel does not show yet (`open`, `item_done`: the inbox voice mode) are
 * `null` too.
 */
export function parseCallEvent(name: string, data: string): CallEvent | null {
  let body: unknown;
  try {
    body = JSON.parse(data);
  } catch {
    return null;
  }
  if (!isRecord(body)) return null;
  const turn = num(body['turn']);
  switch (name) {
    case 'state': {
      const raw = text(body['state']);
      const state = raw === undefined ? undefined : (ENGINE_STATES[raw] ?? raw);
      return state && STATES.includes(state) ? { event: 'state', state: state as CallState } : null;
    }
    case 'transcript': {
      const role = body['role'];
      const line = text(body['text']);
      if ((role !== 'user' && role !== 'assistant') || turn === undefined || line === undefined)
        return null;
      return {
        event: 'transcript',
        role,
        turn,
        text: line,
        ...(body['interrupted'] === true ? { interrupted: true } : {}),
      };
    }
    case 'assistant': {
      const state = text(body['state']);
      if (!state || !ASSISTANT_STATES.includes(state) || turn === undefined) return null;
      return {
        event: 'assistant',
        turn,
        state: state as CallAssistantRow['state'],
        question: text(body['question']),
        text: text(body['text']),
        secs: num(body['secs']),
      };
    }
    case 'timing': {
      const what = text(body['what']);
      const secs = num(body['secs']);
      if (!what || secs === undefined) return null;
      return {
        event: 'timing',
        turn: turn ?? 0,
        what,
        secs,
        ...(typeof body['prepared'] === 'boolean' ? { prepared: body['prepared'] } : {}),
      };
    }
    case 'readback':
    case 'decision': {
      const line = text(body['text']);
      if (line === undefined || turn === undefined) return null;
      return name === 'readback'
        ? { event: 'readback', turn, text: line }
        : { event: 'decision', turn, text: line, source: text(body['source']) };
    }
    case 'verdict': {
      const state = text(body['state']);
      const n = body['n'] === null || body['n'] === undefined ? null : num(body['n']);
      if (!state || n === undefined) return null;
      const confidence = confidenceOf(body['confidence']);
      return {
        event: 'verdict',
        n,
        state,
        text: text(body['text']),
        error: text(body['error']),
        confidence: confidence.level,
        confidenceTurns: confidence.turns,
        revision: num(body['revision']),
      };
    }
    case 'item': {
      const n = num(body['n']);
      const of = num(body['of']);
      const title = text(body['title']);
      if (
        n === undefined ||
        of === undefined ||
        title === undefined ||
        !Number.isInteger(n) ||
        !Number.isInteger(of) ||
        n < 1 ||
        n > of
      )
        return null;
      return { event: 'item', n, of, title };
    }
    case 'ended': {
      const reason = text(body['reason']);
      return reason ? { event: 'ended', reason } : null;
    }
    default:
      return null;
  }
}

/** The SSE event names a call's stream carries that `parseCallEvent` reads. */
export const CALL_EVENT_NAMES = [
  'state',
  'transcript',
  'assistant',
  'timing',
  'readback',
  'decision',
  'verdict',
  'item',
  'ended',
] as const;

export interface CallServices {
  /** Follows the call's event stream (the call so far first); returns the unsubscribe. */
  subscribeCall(callId: string, onEvent: (event: CallEvent) => void): () => void;
  /** Hangs up (`POST …/hangup`, `user_requested`). */
  hangUp(callId: string): Promise<void>;
  /**
   * Confirms (with the verdict's text, or `text` edited) or discards verdict
   * `n` (`POST …/verdicts/{n}`); resolves to the verdict as the hub now keeps it.
   * A confirm names the `revision` of the text the user was shown; when the
   * engine rewrote it since, it rejects with `VoiceCallVerdictRewritten`.
   */
  answerVerdict(
    callId: string,
    n: number,
    action: CallVerdictAction,
    text?: string,
    revision?: number,
  ): Promise<CallVerdict>;
  /** The current time, in ms; stories and tests fix it. */
  now(): number;
  /** Calls `tick` every `ms` until the returned stop; stories and tests drive it. */
  every(ms: number, tick: () => void): () => void;
}

export interface CallVM {
  callId: string;
  title: string;
  state: Accessor<CallState>;
  transcript: Accessor<CallTranscriptLine[]>;
  assistant: Accessor<CallAssistantRow[]>;
  timings: Accessor<CallTiming[]>;
  readbacks: Accessor<CallReadback[]>;
  decisions: Accessor<CallDecision[]>;
  verdicts: Accessor<CallVerdict[]>;
  /** The item an inbox voice mode call is on; undefined for any other call. */
  item: Accessor<CallItem | undefined>;
  /** Why the call ended; undefined while it lasts. */
  endedReason: Accessor<string | undefined>;
  /** Seconds since the answer, whole. */
  elapsedSecs: Accessor<number>;
  /** A hang-up from this surface is in flight. */
  hangingUp: Accessor<boolean>;
  /** The hang-up failed: its message. */
  hangUpError: Accessor<string | undefined>;
  hangUp(): Promise<void>;
  /** The number of the verdict whose answer is in flight. */
  verdictBusy: Accessor<number | undefined>;
  /** The last verdict answer was refused: its message. */
  verdictError: Accessor<string | undefined>;
  /** Confirms (as written, or `text` edited) or discards verdict `n` (WCALL-AREQ5). */
  answerVerdict(n: number, action: CallVerdictAction, text?: string): Promise<void>;
  /** Stops following the call. */
  dispose(): void;
}

export interface CallVMOptions {
  callId: string;
  title: string;
  /** When the call was answered, in ms; default: now. */
  answeredAt?: number;
  /** Called once when the call ends, with the reason (the microphone is released there). */
  onEnded?: (reason: string) => void;
}

/** Folds a call's events into what the panel and the bar show. */
export function createCallVM(services: CallServices, options: CallVMOptions): CallVM {
  const answeredAt = options.answeredAt ?? services.now();
  const [state, setState] = createSignal<CallState>('connecting');
  const [transcript, setTranscript] = createSignal<CallTranscriptLine[]>([]);
  const [assistant, setAssistant] = createSignal<CallAssistantRow[]>([]);
  const [timings, setTimings] = createSignal<CallTiming[]>([]);
  const [readbacks, setReadbacks] = createSignal<CallReadback[]>([]);
  const [decisions, setDecisions] = createSignal<CallDecision[]>([]);
  const [verdicts, setVerdicts] = createSignal<CallVerdict[]>([]);
  const [item, setItem] = createSignal<CallItem | undefined>();
  const [endedReason, setEndedReason] = createSignal<string | undefined>();
  const [elapsedSecs, setElapsed] = createSignal(0);
  const [hangingUp, setHangingUp] = createSignal(false);
  const [hangUpError, setHangUpError] = createSignal<string | undefined>();
  const [verdictBusy, setVerdictBusy] = createSignal<number | undefined>();
  const [verdictError, setVerdictError] = createSignal<string | undefined>();
  const keepVerdict = (verdict: CallVerdict) =>
    setVerdicts(list =>
      list.some(v => v.n === verdict.n)
        ? list.map(v => (v.n === verdict.n ? verdict : v))
        : [...list, verdict],
    );

  const tickElapsed = () =>
    setElapsed(Math.max(0, Math.floor((services.now() - answeredAt) / 1000)));
  tickElapsed();
  let stopClock: (() => void) | undefined = services.every(1000, tickElapsed);

  const end = (reason: string) => {
    if (endedReason() !== undefined) return;
    setEndedReason(reason);
    setState('ended');
    tickElapsed();
    stopClock?.();
    stopClock = undefined;
    options.onEnded?.(reason);
  };

  const unsubscribe = services.subscribeCall(options.callId, frame => {
    switch (frame.event) {
      case 'state':
        if (endedReason() === undefined) setState(frame.state);
        return;
      case 'transcript': {
        const { event: _e, ...line } = frame;
        setTranscript(lines => [...lines, line]);
        return;
      }
      case 'assistant': {
        const { event: _e, ...row } = frame;
        // One row per turn: its outcome replaces "asked", keeping the question.
        setAssistant(rows => {
          const at = rows.findIndex(existing => existing.turn === row.turn);
          if (at < 0) return [...rows, row];
          const merged = { ...rows[at], ...row, question: row.question ?? rows[at]?.question };
          return rows.map((existing, i) => (i === at ? merged : existing));
        });
        return;
      }
      case 'timing': {
        const { event: _e, ...timing } = frame;
        setTimings(list => [...list, timing]);
        return;
      }
      case 'readback': {
        const { event: _e, ...readback } = frame;
        setReadbacks(list => [...list, readback]);
        return;
      }
      case 'decision': {
        const { event: _e, ...decision } = frame;
        setDecisions(list => [...list, decision]);
        return;
      }
      case 'verdict': {
        const { event: _e, ...verdict } = frame;
        keepVerdict(verdict);
        return;
      }
      case 'item': {
        const { event: _e, ...current } = frame;
        setItem(current);
        return;
      }
      case 'ended':
        end(frame.reason);
        return;
    }
  });

  const dispose = () => {
    unsubscribe();
    stopClock?.();
    stopClock = undefined;
  };
  onCleanup(dispose);

  return {
    callId: options.callId,
    title: options.title,
    state,
    transcript,
    assistant,
    timings,
    readbacks,
    decisions,
    verdicts,
    item,
    endedReason,
    elapsedSecs,
    hangingUp,
    hangUpError,
    verdictBusy,
    verdictError,
    async answerVerdict(n, action, text) {
      if (verdictBusy() !== undefined) return;
      setVerdictBusy(n);
      setVerdictError(undefined);
      // A confirm is of the text shown: the hub refuses it if the engine has
      // rewritten the verdict since.
      const shown =
        action === 'confirm' ? verdicts().find(verdict => verdict.n === n)?.revision : undefined;
      try {
        // The hub's answer, at once; its `verdict` event says the same to
        // every other surface following the call.
        keepVerdict(await services.answerVerdict(options.callId, n, action, text, shown));
      } catch (error) {
        if (error instanceof VoiceCallVerdictRewritten) {
          // Show the verdict as it is now, to be read and confirmed again.
          keepVerdict(error.verdict);
          setVerdictError(verdictRewrittenText());
        } else {
          setVerdictError(error instanceof Error ? error.message : String(error));
        }
      } finally {
        setVerdictBusy(undefined);
      }
    },
    async hangUp() {
      if (hangingUp() || endedReason() !== undefined) return;
      setHangingUp(true);
      setHangUpError(undefined);
      try {
        await services.hangUp(options.callId);
        // The hub's `ended` event follows; end here too, so the microphone
        // is released even if the stream has already gone.
        end('user_requested');
      } catch (error) {
        setHangUpError(error instanceof Error ? error.message : String(error));
      } finally {
        setHangingUp(false);
      }
    },
    dispose,
  };
}

/** The call state's words (Voice-Channel.md's states). */
const CALL_STATE_LABELS: Record<CallState, Msg> = {
  connecting: t`Connecting`,
  listening: t`Listening`,
  user_speaking: t`You're speaking`,
  thinking: t`Thinking`,
  speaking: t`Speaking`,
  interrupted: t`Interrupted`,
  reconnecting: t`Reconnecting`,
  ended: t`Call ended`,
  error: t({ ctx: 'call state' })`Error`,
};

/** The call state's words, in the current locale. */
export function callStateLabel(state: CallState): string {
  return format(CALL_STATE_LABELS[state]);
}

/** Why a call ended, in words, in the current locale. */
export function endedReasonText(reason: string): string {
  switch (reason) {
    case 'user_requested':
      return format(t`You hung up.`);
    case 'client_closed':
      return format(t`The call ended when this page closed.`);
    case 'engine_unavailable':
      return format(t`The call could not be connected.`);
    case 'declined':
      return format(t`The call was declined.`);
    default:
      return format(
        t({ comment: 'reason is the server end-reason identifier' })`The call ended (${reason}).`,
      );
  }
}

/** "4:07": minutes and seconds since the answer. */
export function formatElapsed(secs: number): string {
  const minutes = Math.floor(secs / 60);
  const seconds = secs % 60;
  return `${minutes}:${seconds.toString().padStart(2, '0')}`;
}

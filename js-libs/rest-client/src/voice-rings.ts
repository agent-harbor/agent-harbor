/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rings of the user's calls: call requests and urgent calls, which ring
 * every open surface until the first response ends them everywhere
 * (specs/REST-Service/API.md § Voice Input, TTS, and Calls).
 *
 * The wire types here mirror `crates/ah-rest-server/src/voice_rings.rs`
 * (camelCase fields, snake_case enum values). The routes are methods of
 * `ApiClient`; this module holds what they exchange, the stream's event
 * names, and the checked reading of a stream frame and of a lost race.
 */

/** The surface that gives a response: a browser tab, the app, a phone. */
export interface VoiceSurface {
  id: string;
  label: string;
}

/**
 * A surface's capabilities (specs/Voice-Channel.md § Surface capabilities),
 * each absent when a declaration leaves it out: the hub then keeps the one
 * declared before.
 */
export interface VoiceSurfaceCapabilities {
  kind?: 'browser' | 'app' | 'pwa' | 'endpoint';
  mic?: boolean;
  speaker?: boolean;
  screen?: 'none' | 'small' | 'desktop' | 'large';
  inputs?: ('keyboard' | 'pointer' | 'touch' | 'dpad' | 'voice')[];
  /** A device someone other than the user may operate (a TV, a shared room). */
  shared?: boolean;
}

/**
 * A surface as the hub keeps it (`GET /api/v1/voice/surfaces`;
 * specs/Voice-Channel.md § Surface capabilities).
 */
export interface VoiceKnownSurface extends VoiceSurface, VoiceSurfaceCapabilities {
  /** RFC 3339: when it last declared itself or subscribed to the ring stream. */
  lastSeenAt: string;
  /**
   * A page is subscribed to the ring stream as this surface now. A hub that
   * does not report it is read as offline.
   */
  online: boolean;
}

/** A declaration of a surface (`PUT /api/v1/voice/surfaces/{surfaceId}`). */
export interface VoiceSurfaceDeclaration extends VoiceSurfaceCapabilities {
  label: string;
}

export type VoiceRingKind = 'call_request' | 'urgent_call';

/** A ringing call, as `GET /api/v1/voice/rings` lists it. */
export interface VoiceRing {
  ringId: string;
  kind: VoiceRingKind;
  title: string;
  situation: string;
  whoAsks?: string | undefined;
  reason?: string | undefined;
  urgency?: string | undefined;
  whyNow?: string | undefined;
  firstQuestion?: string | undefined;
  /** ISO time the ring ends unanswered. */
  ringEndsAt: string;
  /** The call engine has prepared the call. */
  engineReady: boolean;
  /** The engine's opening line is ready to play at the answer. */
  openingReady: boolean;
}

export type VoiceRingOutcome = 'answered' | 'declined' | 'later' | 'text_me' | 'unanswered';
export type VoiceRingResponse = 'answer' | 'decline' | 'later' | 'text_me';

/** A frame of `GET /api/v1/voice/rings/events`. */
export type VoiceRingEvent =
  | { event: 'ring_started'; ring: VoiceRing }
  | { event: 'ring_updated'; ring: VoiceRing }
  | {
      event: 'ring_ended';
      ringId: string;
      outcome: VoiceRingOutcome;
      by?: VoiceSurface | undefined;
    }
  /** Show on… (WebUI-PRD.md WCALL-AREQ9): show call `callId` on surface `surface`. */
  | { event: 'display'; callId: string; title: string; surface: string };

/** What a response came to: won (with the call an answer opened), or lost to
 * an earlier response, whose outcome and surface the hub's `409` names. */
export type VoiceRingRespondResult =
  | { won: true; outcome: VoiceRingOutcome; callId?: string | undefined }
  | { won: false; outcome: VoiceRingOutcome; by?: VoiceSurface | undefined };

/** The SSE event names of the ring stream. */
export const VOICE_RING_SSE_EVENTS = {
  started: 'ring_started',
  updated: 'ring_updated',
  ended: 'ring_ended',
  display: 'display',
} as const;

const OUTCOMES: readonly string[] = ['answered', 'declined', 'later', 'text_me', 'unanswered'];
const KINDS: readonly string[] = ['call_request', 'urgent_call'];
const SURFACE_KINDS: readonly string[] = ['browser', 'app', 'pwa', 'endpoint'];
const SCREENS: readonly string[] = ['none', 'small', 'desktop', 'large'];
const INPUTS: readonly string[] = ['keyboard', 'pointer', 'touch', 'dpad', 'voice'];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isOutcome(value: unknown): value is VoiceRingOutcome {
  return typeof value === 'string' && OUTCOMES.includes(value);
}

/** The surface in a frame or a refusal; `null` and absent are both none. */
function readSurface(value: unknown): VoiceSurface | undefined {
  if (!isRecord(value)) return undefined;
  const { id, label } = value;
  return typeof id === 'string' && typeof label === 'string' ? { id, label } : undefined;
}

/** A ring from the wire, checked: the fields every surface relies on must be
 * there with their types; optional text is kept only when it is text. */
function readRing(value: unknown): VoiceRing | null {
  if (!isRecord(value)) return null;
  const { ringId, kind, title, situation, ringEndsAt, engineReady, openingReady } = value;
  if (
    typeof ringId !== 'string' ||
    typeof kind !== 'string' ||
    !KINDS.includes(kind) ||
    typeof title !== 'string' ||
    typeof situation !== 'string' ||
    typeof ringEndsAt !== 'string' ||
    typeof engineReady !== 'boolean'
  ) {
    return null;
  }
  const ring: VoiceRing = {
    ringId,
    kind: kind as VoiceRingKind,
    title,
    situation,
    ringEndsAt,
    engineReady,
    // A hub from before the prepared opening sends no `openingReady`.
    openingReady: openingReady === true,
  };
  for (const key of ['whoAsks', 'reason', 'urgency', 'whyNow', 'firstQuestion'] as const) {
    const text = value[key];
    if (typeof text === 'string') ring[key] = text;
  }
  return ring;
}

/**
 * Reads one frame of the ring stream from its SSE event name and data, or
 * `null` for a frame that is not a ring event (an unknown name, data that is
 * not JSON, or a ring missing what a surface needs). A surface drops such a
 * frame rather than show a ring it cannot answer.
 */
export function parseVoiceRingEvent(name: string, data: string): VoiceRingEvent | null {
  let body: unknown;
  try {
    body = JSON.parse(data);
  } catch {
    return null;
  }
  if (!isRecord(body)) return null;
  if (name === VOICE_RING_SSE_EVENTS.started || name === VOICE_RING_SSE_EVENTS.updated) {
    const ring = readRing(body['ring']);
    return ring ? { event: name, ring } : null;
  }
  if (name === VOICE_RING_SSE_EVENTS.ended) {
    const { ringId, outcome } = body;
    if (typeof ringId !== 'string' || !isOutcome(outcome)) return null;
    const by = readSurface(body['by']);
    return by ? { event: name, ringId, outcome, by } : { event: name, ringId, outcome };
  }
  if (name === VOICE_RING_SSE_EVENTS.display) {
    const { callId, title, surface } = body;
    return typeof callId === 'string' && typeof title === 'string' && typeof surface === 'string'
      ? { event: name, callId, title, surface }
      : null;
  }
  return null;
}

/**
 * A surface the hub lists, checked: an id, a label and a last-seen time are
 * required; each capability is kept only when it is one the spec lists.
 */
function readKnownSurface(value: unknown): VoiceKnownSurface | null {
  if (!isRecord(value)) return null;
  const { id, label, lastSeenAt, online, kind, mic, speaker, screen, inputs, shared } = value;
  if (typeof id !== 'string' || typeof label !== 'string' || typeof lastSeenAt !== 'string') {
    return null;
  }
  const surface: VoiceKnownSurface = { id, label, lastSeenAt, online: online === true };
  if (typeof kind === 'string' && SURFACE_KINDS.includes(kind)) {
    surface.kind = kind as NonNullable<VoiceSurfaceCapabilities['kind']>;
  }
  if (typeof mic === 'boolean') surface.mic = mic;
  if (typeof speaker === 'boolean') surface.speaker = speaker;
  if (typeof screen === 'string' && SCREENS.includes(screen)) {
    surface.screen = screen as NonNullable<VoiceSurfaceCapabilities['screen']>;
  }
  if (Array.isArray(inputs)) {
    surface.inputs = inputs.filter(
      (input): input is NonNullable<VoiceSurfaceCapabilities['inputs']>[number] =>
        typeof input === 'string' && INPUTS.includes(input),
    );
  }
  if (typeof shared === 'boolean') surface.shared = shared;
  return surface;
}

/** Reads the list `GET /api/v1/voice/surfaces` returns, dropping malformed surfaces. */
export function readVoiceSurfaces(body: unknown): VoiceKnownSurface[] {
  if (!isRecord(body) || !Array.isArray(body['surfaces'])) return [];
  return body['surfaces'].flatMap(value => {
    const surface = readKnownSurface(value);
    return surface ? [surface] : [];
  });
}

/** Reads the list `GET /api/v1/voice/rings` returns, dropping malformed rings. */
export function readVoiceRings(body: unknown): VoiceRing[] {
  if (!isRecord(body) || !Array.isArray(body['rings'])) return [];
  return body['rings'].flatMap(value => {
    const ring = readRing(value);
    return ring ? [ring] : [];
  });
}

/**
 * The answer to turning the inbox voice mode on
 * (`POST /api/v1/voice/inbox-mode`; specs/Voice-Channel.md § The Inbox Voice
 * Mode): the call it opened, or why it opened none. Nothing waiting and the
 * mode already on are answers (`409`), not failures.
 */
export type VoiceInboxModeStart =
  | { on: true; callId: string }
  | { on: false; reason: 'nothing_waits' }
  | { on: false; reason: 'already_on'; callId: string };

/** Reads the `201` of turning the inbox voice mode on. */
export function readVoiceInboxModeStarted(body: unknown): VoiceInboxModeStart | null {
  if (!isRecord(body) || typeof body['callId'] !== 'string') return null;
  return { on: true, callId: body['callId'] };
}

/**
 * Reads the `409` of turning the inbox voice mode on: the mode is already on
 * (the body names its call) or nothing waits (it names none).
 */
export function readVoiceInboxModeRefusal(body: unknown): VoiceInboxModeStart | null {
  if (!isRecord(body)) return null;
  const callId = body['callId'];
  return typeof callId === 'string'
    ? { on: false, reason: 'already_on', callId }
    : { on: false, reason: 'nothing_waits' };
}

/** Reads a winning response's body. */
export function readVoiceRingWon(body: unknown): VoiceRingRespondResult | null {
  if (!isRecord(body) || !isOutcome(body['outcome'])) return null;
  const callId = body['callId'];
  return typeof callId === 'string'
    ? { won: true, outcome: body['outcome'], callId }
    : { won: true, outcome: body['outcome'] };
}

/**
 * Reads the `409` of a response that lost the race (`{outcome, by}`), or
 * `null` when the body is not that: a `409` for any other reason stays an
 * error.
 */
export function readVoiceRingLost(body: unknown): VoiceRingRespondResult | null {
  if (!isRecord(body) || !isOutcome(body['outcome'])) return null;
  const by = readSurface(body['by']);
  return by
    ? { won: false, outcome: body['outcome'], by }
    : { won: false, outcome: body['outcome'] };
}

/** The route and body of a response on a ring (the two kinds have their own
 * routes: a call request is accepted or declined, an urgent call responded
 * to). Throws for a response the ring's kind does not offer, or Later without
 * a time, so nothing is sent that the hub would refuse. */
export function voiceRingResponseRequest(
  ring: Pick<VoiceRing, 'ringId' | 'kind'>,
  response: VoiceRingResponse,
  surface: VoiceSurface,
  laterUntil?: string,
): { path: string; body: Record<string, unknown> } {
  if (response === 'later' && !laterUntil) {
    throw new Error('a Later response needs the time it is deferred until');
  }
  const id = encodeURIComponent(ring.ringId);
  if (ring.kind === 'call_request') {
    if (response === 'text_me') {
      throw new Error('a call request offers answer, decline and later, not text_me');
    }
    if (response === 'answer') {
      return { path: `/manager/call-requests/${id}/accept`, body: { surface } };
    }
    return {
      path: `/manager/call-requests/${id}/decline`,
      body: response === 'later' ? { surface, later: { until: laterUntil } } : { surface },
    };
  }
  return {
    path: `/manager/urgent-calls/${id}/respond`,
    body: response === 'later' ? { response, surface, laterUntil } : { response, surface },
  };
}

/**
 * One of an answered call's verdicts, as the hub keeps it
 * (`GET`/`POST /api/v1/voice/calls/{callId}/verdicts`; specs/WebUI-PRD.md
 * WCALL-AREQ5): its number (the item's, 1 for a call's one verdict; `null`
 * where the engine numbers it so), its state, its text, the error of one the
 * engine could not write, and the assistant's confidence when the engine
 * gives it.
 */
export interface VoiceCallVerdict {
  n: number | null;
  /** `to_confirm`, `confirmed`, `discarded`, `delegated` or `failed`. */
  state: string;
  text?: string | undefined;
  error?: string | undefined;
  /** The assistant's confidence: `high`, `medium` or `low`. */
  confidence?: string | undefined;
  /** The turns the confidence cites, ascending. */
  confidenceTurns?: number[] | undefined;
  /**
   * Its text's revision: 1 when written, one more each time the engine
   * rewrites it before it is decided. A confirm names the revision the user
   * was shown, so the hub refuses one of a text since rewritten.
   */
  revision?: number | undefined;
}

const CONFIDENCE_LEVELS = ['high', 'medium', 'low'];

/** A verdict's confidence: the hub's `{level, turns}`, or a bare level. */
function readConfidence(value: unknown): { level: string; turns: number[] } | undefined {
  if (typeof value === 'string') {
    return CONFIDENCE_LEVELS.includes(value) ? { level: value, turns: [] } : undefined;
  }
  if (!isRecord(value) || typeof value['level'] !== 'string') return undefined;
  if (!CONFIDENCE_LEVELS.includes(value['level'])) return undefined;
  const turns = Array.isArray(value['turns'])
    ? value['turns'].filter((turn): turn is number => Number.isInteger(turn))
    : [];
  return { level: value['level'], turns };
}

/** What the user does with a verdict. */
export type VoiceCallVerdictAction = 'confirm' | 'discard';

/** Reads a verdict, or `null` when the value is not one. */
export function readVoiceCallVerdict(value: unknown): VoiceCallVerdict | null {
  if (!isRecord(value) || typeof value['state'] !== 'string') return null;
  const n = value['n'];
  if (n !== null && typeof n !== 'number') return null;
  const verdict: VoiceCallVerdict = { n, state: value['state'] };
  for (const key of ['text', 'error'] as const) {
    const field = value[key];
    if (typeof field === 'string') verdict[key] = field;
  }
  const confidence = readConfidence(value['confidence']);
  if (confidence) {
    verdict.confidence = confidence.level;
    if (confidence.turns.length > 0) verdict.confidenceTurns = confidence.turns;
  }
  const revision = value['revision'];
  if (typeof revision === 'number' && Number.isInteger(revision)) verdict.revision = revision;
  return verdict;
}

/**
 * The hub's `409` to a confirm that named a revision the engine has since
 * rewritten (`POST /api/v1/voice/calls/{callId}/verdicts/{n}`): nothing was
 * confirmed, and `verdict` is the verdict as it is now, to show the user so
 * they confirm what it says.
 */
export class VoiceCallVerdictRewritten extends Error {
  override readonly name = 'VoiceCallVerdictRewritten';

  constructor(
    message: string,
    public readonly verdict: VoiceCallVerdict,
  ) {
    super(message);
  }
}

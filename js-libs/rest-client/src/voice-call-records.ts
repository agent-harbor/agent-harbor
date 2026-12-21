/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The call history's records (specs/REST-Service/API.md
 * `GET /api/v1/voice/call-records` and `GET /api/v1/manager/urgent-calls`;
 * specs/WebUI-PRD.md WCALL-AREQ7). A record the hub sends malformed is
 * dropped, and a malformed field of a good record is left out, so one bad
 * record never hides the others.
 */

import type { VoiceRingKind, VoiceRingOutcome } from './voice-rings.js';

/** The user's "was this urgent?" mark of an urgent call. */
export type VoiceUrgentMark = 'yes' | 'no';

/** A verdict, as the record keeps it: its number, state, text and confidence. */
export interface VoiceCallRecordVerdict {
  n: number;
  state: string;
  text?: string;
  /** The thinking assistant's confidence and the turns it cites, when it named one. */
  confidence?: { level: string; turns: number[] };
  /** Its text's revision, which a confirm names (`VoiceCallVerdict.revision`). */
  revision?: number;
}

/** One spoken turn of the call. */
export interface VoiceCallRecordTurn {
  role: string;
  turn: number;
  text: string;
}

/** One call request's or urgent call's record. */
export interface VoiceCallRecord {
  /** The call request's or urgent call's id: its ring's. */
  recordId: string;
  kind: VoiceRingKind;
  title: string;
  /** The call an answer opened. */
  callId?: string;
  /** How the ring ended; absent while it rings. */
  outcome?: VoiceRingOutcome;
  /** The label of the surface that gave the outcome. */
  answeredOn?: string;
  /** Why the answered call ended. */
  endReason?: string;
  origin?: { conversation?: string; session?: string };
  /** The call's decisions, as its `decision` events carried them. */
  decisions: unknown[];
  verdicts: VoiceCallRecordVerdict[];
  /** The call's spoken turns, in order. */
  transcript: VoiceCallRecordTurn[];
  /** The brief the call was placed with. */
  brief?: string;
  /** RFC 3339. */
  rangAt: string;
  answeredAt?: string;
  endedAt?: string;
  situation?: string;
  /** An urgent call's reason, from the closed list. */
  reason?: string;
  /** An urgent call's urgency: `high` or `critical`. */
  urgency?: string;
  /** An urgent call's one-sentence Why now. */
  whyNow?: string;
  urgentMark?: VoiceUrgentMark;
}

const KINDS: readonly string[] = ['call_request', 'urgent_call'];
const OUTCOMES: readonly string[] = ['answered', 'declined', 'later', 'text_me', 'unanswered'];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function text(value: unknown): string | undefined {
  return typeof value === 'string' ? value : undefined;
}

function readVerdict(
  value: Record<string, unknown>,
  n: number,
  state: string,
): VoiceCallRecordVerdict {
  const verdict: VoiceCallRecordVerdict = { n, state };
  const body = text(value['text']);
  if (body !== undefined) verdict.text = body;
  const confidence = value['confidence'];
  if (isRecord(confidence) && typeof confidence['level'] === 'string') {
    const turns = Array.isArray(confidence['turns'])
      ? confidence['turns'].filter((t): t is number => typeof t === 'number')
      : [];
    verdict.confidence = { level: confidence['level'], turns };
  }
  const revision = value['revision'];
  if (typeof revision === 'number' && Number.isInteger(revision)) verdict.revision = revision;
  return verdict;
}

function readRecord(value: unknown): VoiceCallRecord | null {
  if (!isRecord(value)) return null;
  const recordId = text(value['recordId']);
  const kind = text(value['kind']);
  const title = text(value['title']);
  const rangAt = text(value['rangAt']);
  if (!recordId || !kind || !KINDS.includes(kind) || title === undefined || !rangAt) return null;
  const record: VoiceCallRecord = {
    recordId,
    kind: kind as VoiceRingKind,
    title,
    rangAt,
    decisions: Array.isArray(value['decisions']) ? value['decisions'] : [],
    verdicts: (Array.isArray(value['verdicts']) ? value['verdicts'] : []).flatMap(verdict =>
      isRecord(verdict) && typeof verdict['n'] === 'number' && typeof verdict['state'] === 'string'
        ? [readVerdict(verdict, verdict['n'], verdict['state'])]
        : [],
    ),
    transcript: (Array.isArray(value['transcript']) ? value['transcript'] : []).flatMap(turn =>
      isRecord(turn) &&
      typeof turn['role'] === 'string' &&
      typeof turn['turn'] === 'number' &&
      typeof turn['text'] === 'string'
        ? [{ role: turn['role'], turn: turn['turn'], text: turn['text'] }]
        : [],
    ),
  };
  const brief = text(value['brief']);
  if (brief !== undefined) record.brief = brief;
  const outcome = text(value['outcome']);
  if (outcome && OUTCOMES.includes(outcome)) record.outcome = outcome as VoiceRingOutcome;
  const mark = text(value['urgentMark']);
  if (mark === 'yes' || mark === 'no') record.urgentMark = mark;
  for (const key of [
    'callId',
    'answeredOn',
    'endReason',
    'answeredAt',
    'endedAt',
    'situation',
    'reason',
    'urgency',
    'whyNow',
  ] as const) {
    const field = text(value[key]);
    if (field !== undefined) record[key] = field;
  }
  const origin = value['origin'];
  if (isRecord(origin)) {
    const conversation = text(origin['conversation']);
    const session = text(origin['session']);
    if (conversation) record.origin = { conversation };
    else if (session) record.origin = { session };
  }
  return record;
}

/** Reads `{ "records": [...] }`, dropping the malformed records. */
export function readVoiceCallRecords(body: unknown): VoiceCallRecord[] {
  if (!isRecord(body) || !Array.isArray(body['records'])) return [];
  return body['records'].flatMap(value => {
    const record = readRecord(value);
    return record ? [record] : [];
  });
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed rows of answered questions (specs/Design-System/WebUI/feedback.md
 * FB-20; specs/WebUI-PRD.md § Human Feedback System, "Feedback Response in
 * Timeline"). An answered feedback request leaves one row in its session's
 * feed, authored by whoever answered it — the request's `respondedBy`: "You"
 * for the viewer, otherwise that operator in the `operator` author colour
 * (activity-feed.md FST-1, FST-4) — with the question's title, the answer and
 * the time.
 *
 * The session's events do not carry the answer (it is recorded on the
 * request, `GET /api/v1/tasks/{id}/feedback`), so the rows are built here
 * from the requests and placed among the feed's rows by the time of the
 * answer. Pure: the same requests, viewer and feed give the same rows.
 */

import type { FeedbackResponseItem } from '@agent-harbor/rest-client';
import type { ActivityRow } from '@agent-harbor/webui-shared/lib/activity-presentation';
import {
  humanAuthorsAmong,
  insertItemsByTime,
  selfAuthor,
  timeLabelOf,
  timeTitleOf,
  type FeedAuthor,
  type FeedItem,
} from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

/** The viewer, as the feed knows it (`ActivityFeed`'s `self`). */
export interface FeedViewer {
  id?: string;
  name?: string;
}

/** The answer as the row's second line shows it (FB-20). */
export interface AnsweredQuestionAnswer {
  /**
   * The choice's label (or labels), the text, "Approved" / "Rejected",
   * "Acknowledged", "Form answered", or "Answered" for a shape the row does
   * not know.
   */
  text: string;
  /** A form's answer (or an unknown shape): a one-line summary and the JSON the expand control shows. */
  form?: { summary: string; json: string };
  /** The free text the answerer added to any answer (the request's `comment`). */
  comment?: string;
}

/** One answered question's row. */
export interface AnsweredQuestionRow {
  /** The feed item's id: `answered:<request id>`. */
  id: string;
  request: FeedbackResponseItem;
  /** Who answered: `self`, an `operator`, or `system` when the server recorded no one. */
  author: FeedAuthor;
  answer: AnsweredQuestionAnswer;
  /** When the answer was recorded (the answered request's `updatedAt`), Unix ms; 0 when unknown. */
  atMs: number;
}

/** The prefix of an answered question's feed item id. */
export const ANSWERED_ITEM_PREFIX = 'answered:';

/**
 * The answerer the server did not record while the viewer is identified: a
 * Manager's answer (Agent-Feedback.md § "Read the response": `respondedBy`
 * is absent for one). Never drawn as the viewer.
 */
const UNRECORDED: FeedAuthor = { role: 'system', name: 'Answered', initials: '' };

const millis = (iso: string | undefined): number => {
  const ms = iso ? Date.parse(iso) : NaN;
  return Number.isFinite(ms) && ms > 0 ? ms : 0;
};

/**
 * The answered requests, one per request id (the latest record of it when
 * a list repeats one, as a refetch racing an update can), in the order they
 * were answered. One answer is one row: a Manager's reframed question stands
 * in its original's place (TDP-AREQ26), so when both are answered here the
 * original (which the reframed question's answer resolved) draws none.
 */
export function answeredRequestsOf(
  requests: readonly FeedbackResponseItem[],
): FeedbackResponseItem[] {
  const byId = new Map<string, FeedbackResponseItem>();
  for (const request of requests) {
    if (request.status !== 'answered') continue;
    const known = byId.get(request.id);
    if (!known || millis(request.updatedAt) >= millis(known.updatedAt))
      byId.set(request.id, request);
  }
  const reframedOriginals = new Set(
    [...byId.values()].map(request => request.reframes?.requestId).filter(Boolean),
  );
  return [...byId.values()]
    .filter(request => !reframedOriginals.has(request.id))
    .sort((a, b) => millis(a.updatedAt) - millis(b.updatedAt));
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/** A value on one line: strings as they are, anything else as compact JSON. */
function inline(value: unknown): string {
  if (typeof value === 'string') return value;
  if (Array.isArray(value) && value.every(v => typeof v === 'string')) return value.join(', ');
  return JSON.stringify(value) ?? '';
}

/** `key: value · key: value`, the reserved `annotations` left out (it has its own view). */
function summaryOf(response: Record<string, unknown>): string {
  return Object.entries(response)
    .filter(([key]) => key !== 'annotations')
    .map(([key, value]) => `${key}: ${inline(value)}`)
    .join(' · ');
}

function formAnswer(text: string, response: unknown): AnsweredQuestionAnswer {
  const json = JSON.stringify(response ?? null, null, 2);
  const summary = isRecord(response) ? summaryOf(response) : inline(response);
  return { text, form: { summary, json } };
}

/**
 * The answer as the row shows it (FB-20), with the answerer's comment, from
 * the response shapes of
 * specs/Agent-Feedback.md § "Read the response": `{ text }`,
 * `{ selectedOptions }` (shown by the options' labels), `{ confirmed }`,
 * `{ acknowledged }`, a related-options request's `{ answers }`, and a
 * `custom_form`'s own JSON ("Form answered", a summary, the JSON to expand).
 */
export function answerOf(request: FeedbackResponseItem): AnsweredQuestionAnswer {
  const answer = answerShapeOf(request);
  const comment = request.comment?.trim();
  return comment ? { ...answer, comment } : answer;
}

function answerShapeOf(request: FeedbackResponseItem): AnsweredQuestionAnswer {
  const response = request.response;
  if (request.type === 'custom_form') return formAnswer('Form answered', response);
  if (!isRecord(response)) return formAnswer('Answered', response);
  if (isRecord(response['answers'])) {
    const parts = Object.entries(response['answers']).map(
      ([header, labels]) => `${header}: ${inline(labels)}`,
    );
    if (parts.length > 0) return { text: parts.join(' · ') };
  }
  const selected = response['selectedOptions'];
  if (Array.isArray(selected) && selected.length > 0) {
    const labels = selected.map(id => {
      const option = request.options?.find(candidate => candidate.id === id);
      return option?.label ?? String(id);
    });
    return { text: labels.join(', ') };
  }
  if (typeof response['confirmed'] === 'boolean')
    return { text: response['confirmed'] ? 'Approved' : 'Rejected' };
  if (response['acknowledged'] === true) return { text: 'Acknowledged' };
  const text = response['text'];
  if (typeof text === 'string' && text.trim() !== '') return { text };
  return formAnswer('Answered', response);
}

/**
 * Who answered each request: the viewer ("You", matched by user id) or an
 * operator for a recorded `respondedBy`. With none recorded, the viewer when the viewer has
 * no identity (a single-user daemon authenticates nobody, so its one person
 * answered), else no one ("Answered"): an unrecorded answerer is never drawn
 * as the viewer while the viewer is known.
 */
function authorsOf(
  requests: readonly FeedbackResponseItem[],
  items: readonly FeedItem[],
  viewer: FeedViewer,
): (request: FeedbackResponseItem) => FeedAuthor {
  const identities = requests
    .map(request => request.respondedBy?.trim() ?? '')
    .filter(identity => identity !== '');
  const authors = humanAuthorsAmong(items, identities, viewer);
  const anonymousViewer = viewer.id === undefined;
  return request => {
    const identity = request.respondedBy?.trim() ?? '';
    if (identity !== '') return authors.get(identity)!;
    return anonymousViewer ? selfAuthor(viewer) : UNRECORDED;
  };
}

/** The feed item standing for an answered question's row (the host draws it, `renderCard`). */
function itemOf(row: AnsweredQuestionRow): FeedItem {
  const title = row.request.question;
  const text = `${title}\n${row.answer.text}`;
  const activityRow: ActivityRow = {
    id: row.id,
    kind: 'event',
    category: 'user',
    events: [],
    members: [],
    // No session event stands behind it.
    primary: -1,
    title,
    detail: row.answer.text,
    text,
    clampLines: null,
    state: 'ok',
    failed: 0,
    startMs: row.atMs,
    endMs: row.atMs,
  };
  return {
    id: row.id,
    // A human act: it stays in view in every style (Executive keeps human
    // messages out of the turn summaries, FST-B-19).
    kind: 'user',
    category: 'user',
    author: row.author,
    showMark: false,
    runStart: false,
    authorChange: false,
    state: 'ok',
    title,
    rawTitle: title,
    detail: row.answer.text,
    verb: title,
    subject: '',
    outputLines: [],
    moreLines: 0,
    allLines: text.split('\n'),
    stderrLines: [],
    hasStderr: false,
    text,
    durationMs: 0,
    startMs: row.atMs,
    endMs: row.atMs,
    failed: 0,
    depth: 0,
    sizeLabel: '',
    children: [],
    row: activityRow,
    timeLabel: timeLabelOf(row.atMs),
    timeTitle: timeTitleOf(row.atMs, 0),
    rawEvents: [row.request],
    facts: [{ label: 'Question', value: row.request.id, mono: true }],
    output: '',
  };
}

/**
 * The feed with one row per answered question among `requests`, placed by
 * the time of its answer, and the rows by item id for the host to draw.
 */
export function withAnsweredQuestions(
  items: readonly FeedItem[],
  requests: readonly FeedbackResponseItem[],
  viewer: FeedViewer,
): { items: FeedItem[]; rows: Map<string, AnsweredQuestionRow> } {
  const answered = answeredRequestsOf(requests);
  const rows = new Map<string, AnsweredQuestionRow>();
  const authorOf = authorsOf(answered, items, viewer);
  for (const request of answered) {
    const id = `${ANSWERED_ITEM_PREFIX}${request.id}`;
    rows.set(id, {
      id,
      request,
      author: authorOf(request),
      answer: answerOf(request),
      atMs: millis(request.updatedAt),
    });
  }
  return { items: insertItemsByTime(items, [...rows.values()].map(itemOf)), rows };
}

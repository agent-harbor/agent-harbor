/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Answered feedback requests of a shared session (feedback.md FB-20): one
 * the viewer answered (the feed's "You" row), one another operator answered
 * (their name in the operator colour), and an agent's form answered by the
 * viewer ("Form answered", a summary and its JSON). The answers fall among
 * the session's own events, so each row stands at its moment in the feed.
 * Stand-in data only; every person is invented.
 */

import type { FeedbackResponseItem } from '@agent-harbor/webui-shared/api';

/** The viewer of the answered-question stories (the feed's "You"). */
export const ANSWERED_FEEDBACK_VIEWER = { id: 'alice@acme.dev', name: 'Alice Moreau' };
/** The other operator sharing the session. */
export const ANSWERED_FEEDBACK_OPERATOR = 'bob@acme.dev';

/** An event's time in Unix ms (numbers as they are, ISO strings parsed); 0 when it has none. */
function eventMs(event: unknown): number {
  const raw = (event as { timestamp?: unknown } | null)?.timestamp;
  const ms = typeof raw === 'number' ? raw : typeof raw === 'string' ? Date.parse(raw) : NaN;
  return Number.isFinite(ms) && ms > 0 ? ms : 0;
}

/**
 * The three answered requests, answered at a third, a half and two thirds
 * of the way through `events` (just after the event there), or a minute
 * apart from now when the events carry no time.
 */
export function answeredFeedbackRequests(
  sessionId: string,
  events: readonly unknown[],
): FeedbackResponseItem[] {
  const times = events
    .map(eventMs)
    .filter(ms => ms > 0)
    .sort((a, b) => a - b);
  const at = (fraction: number, fallbackMinutes: number): string => {
    const ms =
      times.length > 0
        ? times[Math.min(times.length - 1, Math.floor(times.length * fraction))]! + 1
        : Date.now() - fallbackMinutes * 60_000;
    return new Date(ms).toISOString();
  };
  const asked = (answeredAt: string) => new Date(Date.parse(answeredAt) - 120_000).toISOString();
  const base = (id: string, answeredAt: string) => ({
    id,
    taskId: 'task-oauth2',
    sessionId,
    status: 'answered' as const,
    createdAt: asked(answeredAt),
    updatedAt: answeredAt,
    links: {
      self: `/api/v1/tasks/task-oauth2/feedback/${id}`,
      respond: `/api/v1/tasks/task-oauth2/feedback/${id}/respond`,
    },
  });
  const first = at(1 / 3, 30);
  const second = at(1 / 2, 20);
  const third = at(2 / 3, 10);
  return [
    {
      ...base('fb-answered-token-store', first),
      type: 'options',
      question: 'Where should refresh tokens be stored?',
      options: [
        { id: 'redis', label: 'Redis, with a TTL per token' },
        { id: 'postgres', label: 'Postgres, beside the sessions table' },
      ],
      response: { selectedOptions: ['postgres'] },
      respondedBy: ANSWERED_FEEDBACK_VIEWER.id,
    },
    {
      ...base('fb-answered-rotation', second),
      type: 'confirmation',
      question: 'Revoke every session of a user whose refresh token is reused?',
      response: { confirmed: true },
      respondedBy: ANSWERED_FEEDBACK_OPERATOR,
    },
    {
      ...base('fb-answered-limits', third),
      type: 'custom_form',
      question: 'Set the rotation limits',
      response: { graceSeconds: 30, maxFamilySize: 12, notifyOwner: true },
      respondedBy: ANSWERED_FEEDBACK_VIEWER.id,
    },
  ];
}

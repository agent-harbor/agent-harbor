/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FB-20 (specs/Design-System/WebUI/feedback.md § 2.4): an answered question
 * leaves one feed row authored by whoever answered it, the request's
 * `respondedBy` — "You" for the viewer's own answer, otherwise that
 * operator in the `operator` author colour.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import { ActivityFeed } from '../ActivityFeed';
import type { SessionEvent } from '~/lib/api';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

const SESSION = 'session-shared-1';
const VIEWER_A = { id: 'alice@acme.dev', name: 'Alice Moreau' };
const OPERATOR_B = 'bob@acme.dev';

/** One answered `options` request of the shared session, answered by `respondedBy`. */
function answeredRequest(
  respondedBy: string,
  overrides: Partial<FeedbackResponseItem> = {},
): FeedbackResponseItem {
  return {
    id: 'fb-sidebar-layout',
    taskId: 'task-shared-1',
    sessionId: SESSION,
    type: 'options',
    question: 'Which layout should the sidebar use?',
    options: [
      { id: 'rail', label: 'Icon rail' },
      { id: 'tree', label: 'Full tree' },
    ],
    status: 'answered',
    response: { selectedOptions: ['tree'] },
    respondedBy,
    createdAt: '2026-12-10T10:00:00Z',
    updatedAt: '2026-12-10T10:05:00Z',
    links: { self: '/api/v1/tasks/task-shared-1/feedback/fb-sidebar-layout', respond: '' },
    ...overrides,
  } as FeedbackResponseItem;
}

/** The session's own activity: the agent at work before and after the answer. */
const SESSION_EVENTS: SessionEvent[] = [
  {
    type: 'thought',
    sessionId: SESSION,
    thought: 'Asking which sidebar layout to build',
    timestamp: Date.parse('2026-12-10T09:59:00Z'),
  } as SessionEvent,
  {
    type: 'thought',
    sessionId: SESSION,
    thought: 'Building the full tree sidebar',
    timestamp: Date.parse('2026-12-10T10:06:00Z'),
  } as SessionEvent,
];

function renderFeed(answered: FeedbackResponseItem[]) {
  return render(() => (
    <ActivityFeed
      sessionId={SESSION}
      sessionStatus="completed"
      initialEvents={SESSION_EVENTS}
      initialEventsOwnerSessionId={SESSION}
      subscribeToSessionEvents={vi.fn(() => () => {})}
      self={VIEWER_A}
      answeredQuestions={answered}
    />
  ));
}

const answeredRows = () =>
  Array.from(document.querySelectorAll<HTMLElement>('[data-answered-question]'));

describe('FB-20: the feed row of an answered question', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it.fails('a_question_answered_by_another_operator_is_not_shown_as_yours', async () => {
    const logPath = writeTestLog(
      'a_question_answered_by_another_operator_is_not_shown_as_yours',
      [
        `viewer=${VIEWER_A.id}`,
        `respondedBy=${OPERATOR_B}`,
        'expected=one answered row authored by the other operator in the operator colour',
        'control=the viewer’s own answer shows as You in the self colour',
      ].join('\n'),
    );

    // Operator B answered; the list carries the same answer twice (a refetch
    // racing a stream update) beside a still-open question: one row.
    renderFeed([
      answeredRequest(OPERATOR_B),
      answeredRequest(OPERATOR_B),
      answeredRequest('', {
        id: 'fb-still-open',
        question: 'Keep the old sidebar behind a flag?',
        status: 'pending',
        response: undefined,
      }),
    ]);

    await waitFor(() => {
      expect(answeredRows(), `log: ${logPath}`).toHaveLength(1);
    });
    const row = answeredRows()[0]!;
    expect(row.getAttribute('data-author'), `log: ${logPath}`).toBe('operator');
    expect(row.textContent, `log: ${logPath}`).toContain(OPERATOR_B);
    expect(row.textContent, `log: ${logPath}`).toContain('Which layout should the sidebar use?');
    expect(row.textContent, `log: ${logPath}`).toContain('Full tree');
    expect(row.textContent, `log: ${logPath}`).not.toMatch(/\bYou\b/);
    const by = row.querySelector<HTMLElement>('[data-answered-by]');
    expect(by?.style.color, `log: ${logPath}`).toMatch(/^var\(--author-operator-[0-7]\)$/);
    // The answered row sits in the feed between the activity before and after it.
    const feedText = document.body.textContent ?? '';
    expect(feedText.indexOf('Asking which sidebar layout'), `log: ${logPath}`).toBeLessThan(
      feedText.indexOf('Which layout should the sidebar use?'),
    );
    expect(
      feedText.indexOf('Which layout should the sidebar use?'),
      `log: ${logPath}`,
    ).toBeLessThan(feedText.indexOf('Building the full tree sidebar'));
    expect(feedText, `log: ${logPath}`).not.toContain('Keep the old sidebar behind a flag?');

    // Control: the viewer's own answer is "You", in the viewer's colour.
    cleanup();
    renderFeed([answeredRequest(VIEWER_A.id)]);
    await waitFor(() => {
      expect(answeredRows(), `log: ${logPath}`).toHaveLength(1);
    });
    const own = answeredRows()[0]!;
    expect(own.getAttribute('data-author'), `log: ${logPath}`).toBe('self');
    const ownBy = own.querySelector<HTMLElement>('[data-answered-by]');
    expect(ownBy?.textContent, `log: ${logPath}`).toBe('You');
    expect(ownBy?.style.color, `log: ${logPath}`).toBe('var(--author-self)');
    expect(own.textContent, `log: ${logPath}`).not.toContain(VIEWER_A.id);
  });
});

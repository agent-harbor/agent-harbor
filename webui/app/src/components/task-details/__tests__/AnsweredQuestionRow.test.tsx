/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FB-20 (specs/Design-System/WebUI/feedback.md § 2.4): an answered question
 * leaves one feed row authored by whoever answered it, the request's
 * `respondedBy` — "You" for the viewer's own answer, otherwise that
 * operator in the `operator` author colour.
 */

import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { createSignal } from 'solid-js';
import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import { ActivityFeed } from '../ActivityFeed';
import type { SessionEvent } from '~/lib/api';

function appendTestLog(path: string, lines: string[]): void {
  appendFileSync(path, `\n${lines.join('\n')}\n`);
}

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

/** What the feed rendered, for the test's log. */
const renderedRows = () =>
  answeredRows().map(
    row =>
      `row author=${row.getAttribute('data-author')} by=${
        row.querySelector<HTMLElement>('[data-answered-by]')?.style.color ?? ''
      } text=${JSON.stringify(row.textContent)}`,
  );

describe('FB-20: the feed row of an answered question', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('a_question_answered_by_another_operator_is_not_shown_as_yours', async () => {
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
    appendTestLog(logPath, ['rendered (operator B answered):', ...renderedRows()]);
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
    appendTestLog(logPath, ['rendered (viewer A answered):', ...renderedRows()]);
    const own = answeredRows()[0]!;
    expect(own.getAttribute('data-author'), `log: ${logPath}`).toBe('self');
    const ownBy = own.querySelector<HTMLElement>('[data-answered-by]');
    expect(ownBy?.textContent, `log: ${logPath}`).toBe('You');
    expect(ownBy?.style.color, `log: ${logPath}`).toBe('var(--author-self)');
    expect(own.textContent, `log: ${logPath}`).not.toContain(VIEWER_A.id);
  });

  it('shows the answerer’s comment, and sets a long answer to truncate (layout itself is the story’s)', async () => {
    const logPath = writeTestLog(
      'answered-question-row-comment-and-long-answer',
      'a text answer of 400 characters with a comment; expected: truncated, the comment shown',
    );
    const long = 'Use the full tree. '.repeat(20).trim();
    renderFeed([
      answeredRequest(OPERATOR_B, {
        type: 'question',
        options: [],
        response: { text: long },
        comment: 'Keep the rail for phones',
      }),
    ]);
    await waitFor(() => expect(answeredRows(), `log: ${logPath}`).toHaveLength(1));
    appendTestLog(logPath, renderedRows());
    const row = answeredRows()[0]!;
    const answer = row.querySelector<HTMLElement>('[data-answer]')!;
    expect(answer.textContent, `log: ${logPath}`).toBe(long);
    // The answer gives way to the row's width (ellipsis), never widens the feed.
    expect(answer.classList.contains('truncate'), `log: ${logPath}`).toBe(true);
    expect(answer.classList.contains('min-w-0'), `log: ${logPath}`).toBe(true);
    expect(answer.classList.contains('shrink-0'), `log: ${logPath}`).toBe(false);
    expect(row.querySelector('[data-answer-comment]')?.textContent, `log: ${logPath}`).toContain(
      'Keep the rail for phones',
    );
  });

  it('dims an answered row past the pending fork, keeps it dimmed across rebuilds, and puts the composer before it', async () => {
    const logPath = writeTestLog(
      'answered-question-row-dimmed-past-fork',
      [
        'three calls (10:00:01, :02, :03); an answer at 10:00:02.500',
        'fork after the first call: answer dimmed; the rows rebuilt: still dimmed',
        'fork after the second call: the composer stands before the answer, which is dimmed',
        'fork after the third call: the answer is before the fork, not dimmed',
      ].join('\n'),
    );
    const [forkCardId, setForkCardId] = createSignal<string | null>(null);
    const answer = () => answeredRequest(OPERATOR_B, { updatedAt: '2026-12-10T10:00:02.500Z' });
    const [answered, setAnswered] = createSignal([answer()]);
    const call = (command: string, second: number) =>
      ({
        type: 'tool_execution',
        sessionId: SESSION,
        tool_name: 'bash',
        tool_args: { command },
        ts: `2026-12-10T10:00:0${second}.000Z`,
      }) as SessionEvent;
    render(() => (
      <ActivityFeed
        sessionId={SESSION}
        sessionStatus="completed"
        initialEvents={[call('printf one', 1), call('printf two', 2), call('printf three', 3)]}
        initialEventsOwnerSessionId={SESSION}
        subscribeToSessionEvents={vi.fn(() => () => {})}
        verbosity={2}
        onBranch={() => {}}
        forkCardId={forkCardId()}
        onForkSlot={() => {}}
        self={VIEWER_A}
        answeredQuestions={answered()}
      />
    ));
    let ids: string[] = [];
    await waitFor(() => {
      ids = [...document.querySelectorAll<HTMLElement>('[data-card-id]')].map(
        card => card.dataset['cardId'] ?? '',
      );
      expect(ids, `log: ${logPath}`).toHaveLength(3);
      expect(answeredRows(), `log: ${logPath}`).toHaveLength(1);
    });
    const dimmed = () => answeredRows()[0]!.closest('[data-dimmed]') !== null;
    const slot = () => document.querySelector<HTMLElement>('[data-testid="fork-composer-slot"]');
    expect(dimmed(), `log: ${logPath}`).toBe(false);

    // Forked after the first call: the answer (after the second) is past it.
    setForkCardId(ids[0]!);
    await waitFor(() => expect(dimmed(), `log: ${logPath}`).toBe(true));
    // The rows rebuilt (a refetch of the requests): still dimmed.
    setAnswered([answer()]);
    await waitFor(() => expect(answeredRows(), `log: ${logPath}`).toHaveLength(1));
    expect(dimmed(), `log: ${logPath}`).toBe(true);

    // Forked after the second call: the answer is the first row past it, so
    // the composer's slot stands before it, not after it.
    setForkCardId(ids[1]!);
    await waitFor(() => expect(slot(), `log: ${logPath}`).not.toBeNull());
    expect(dimmed(), `log: ${logPath}`).toBe(true);
    expect(
      slot()!.compareDocumentPosition(answeredRows()[0]!) & Node.DOCUMENT_POSITION_FOLLOWING,
      `log: ${logPath}`,
    ).toBeTruthy();
    expect(
      document.querySelectorAll('[data-testid="fork-composer-slot"]'),
      `log: ${logPath}`,
    ).toHaveLength(1);

    // Forked after the third call: the answer comes before the fork.
    setForkCardId(ids[2]!);
    await waitFor(() => expect(dimmed(), `log: ${logPath}`).toBe(false));
    appendTestLog(logPath, [`card ids=${ids.join(',')}`, ...renderedRows()]);
  });

  it('turns the viewer’s own answer into You once the viewer is known', async () => {
    const logPath = writeTestLog(
      'answered-question-row-late-viewer',
      'the viewer identity arrives after the feedback list; expected: the row becomes You',
    );
    const [self, setSelf] = createSignal<{ id?: string; name?: string } | undefined>(undefined);
    render(() => (
      <ActivityFeed
        sessionId={SESSION}
        sessionStatus="completed"
        initialEvents={SESSION_EVENTS}
        initialEventsOwnerSessionId={SESSION}
        subscribeToSessionEvents={vi.fn(() => () => {})}
        self={self()}
        answeredQuestions={[answeredRequest(VIEWER_A.id)]}
      />
    ));
    await waitFor(() => expect(answeredRows(), `log: ${logPath}`).toHaveLength(1));
    appendTestLog(logPath, ['before the viewer is known:', ...renderedRows()]);
    expect(answeredRows()[0]!.getAttribute('data-author'), `log: ${logPath}`).toBe('operator');
    setSelf({ id: VIEWER_A.id });
    await waitFor(() =>
      expect(answeredRows()[0]!.getAttribute('data-author'), `log: ${logPath}`).toBe('self'),
    );
    appendTestLog(logPath, ['after:', ...renderedRows()]);
    expect(
      answeredRows()[0]!.querySelector('[data-answered-by]')?.textContent,
      `log: ${logPath}`,
    ).toBe('You');
  });
});

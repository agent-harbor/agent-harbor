/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FB-20 (specs/Design-System/WebUI/feedback.md § 2.4) — the answered-question
 * rows' view model, `answered-question-vm.ts`: one row per answer, the answer
 * per response shape (specs/Agent-Feedback.md § "Read the response"), the
 * author from `respondedBy` in the colour the feed already gives that person,
 * and the row's place by time. Pure: no DOM, no mocks.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';
import { toFeedItems } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';
import { DEFAULT_VERBOSITY } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { answerOf, answeredRequestsOf, withAnsweredQuestions } from '../answered-question-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function request(overrides: Partial<FeedbackResponseItem> = {}): FeedbackResponseItem {
  return {
    id: 'fb-1',
    taskId: 'task-1',
    sessionId: 'session-1',
    type: 'question',
    question: 'Which database should the cache use?',
    status: 'answered',
    response: { text: 'Postgres' },
    respondedBy: 'bob@acme.dev',
    createdAt: '2026-12-10T10:00:00Z',
    updatedAt: '2026-12-10T10:05:00Z',
    links: { self: '/fb-1', respond: '/fb-1/respond' },
    ...overrides,
  } as FeedbackResponseItem;
}

describe('answered-question-vm (FB-20)', () => {
  it('keeps one answered record per request, the latest, in answer order', () => {
    const log = writeTestLog('answered-question-vm-one-per-request', 'dedupe and order');
    const rows = answeredRequestsOf([
      request({ id: 'fb-2', updatedAt: '2026-12-10T10:09:00Z' }),
      request({ id: 'fb-1', updatedAt: '2026-12-10T10:05:00Z', response: { text: 'old' } }),
      request({ id: 'fb-1', updatedAt: '2026-12-10T10:06:00Z', response: { text: 'new' } }),
      request({ id: 'fb-3', status: 'pending' }),
      request({ id: 'fb-4', status: 'expired' }),
      request({ id: 'fb-5', status: 'withdrawn' }),
    ]);
    expect(
      rows.map(r => r.id),
      `log: ${log}`,
    ).toEqual(['fb-1', 'fb-2']);
    expect(rows[0]!.response, `log: ${log}`).toEqual({ text: 'new' });
  });

  it('shows each response shape as the row’s answer', () => {
    const log = writeTestLog('answered-question-vm-answer-shapes', 'answer shapes');
    const options = [
      { id: 'pg', label: 'Postgres' },
      { id: 'redis', label: 'Redis' },
    ];
    expect(
      answerOf(
        request({ type: 'options', options, response: { selectedOptions: ['redis', 'pg'] } }),
      ),
      `log: ${log}`,
    ).toEqual({ text: 'Redis, Postgres' });
    // An id no option carries is shown as sent.
    expect(
      answerOf(request({ type: 'options', options, response: { selectedOptions: ['sqlite'] } })),
      `log: ${log}`,
    ).toEqual({ text: 'sqlite' });
    expect(answerOf(request({ response: { text: 'Postgres' } })), `log: ${log}`).toEqual({
      text: 'Postgres',
    });
    expect(
      answerOf(request({ type: 'confirmation', response: { confirmed: true } })),
      `log: ${log}`,
    ).toEqual({ text: 'Approved' });
    expect(
      answerOf(request({ type: 'confirmation', response: { confirmed: false } })),
      `log: ${log}`,
    ).toEqual({ text: 'Rejected' });
    expect(
      answerOf(request({ type: 'information', response: { acknowledged: true } })),
      `log: ${log}`,
    ).toEqual({ text: 'Acknowledged' });
    expect(
      answerOf(request({ response: { answers: { Engine: ['Postgres'], Size: ['Small'] } } })),
      `log: ${log}`,
    ).toEqual({ text: 'Engine: Postgres · Size: Small' });

    const form = answerOf(
      request({
        type: 'custom_form',
        response: { memoryBudgetMb: 4096, reviewer: 'alice@acme.dev', annotations: [] },
      }),
    );
    expect(form.text, `log: ${log}`).toBe('Form answered');
    expect(form.form?.summary, `log: ${log}`).toBe(
      'memoryBudgetMb: 4096 · reviewer: alice@acme.dev',
    );
    expect(JSON.parse(form.form!.json), `log: ${log}`).toEqual({
      memoryBudgetMb: 4096,
      reviewer: 'alice@acme.dev',
      annotations: [],
    });

    // A shape the row does not know keeps its JSON reachable.
    const unknown = answerOf(request({ response: { surprise: 1 } }));
    expect(unknown.text, `log: ${log}`).toBe('Answered');
    expect(unknown.form?.summary, `log: ${log}`).toBe('surprise: 1');
  });

  it('gives the answerer the colour their own messages have in the feed', () => {
    const log = writeTestLog('answered-question-vm-operator-colour', 'one person, one colour');
    // Two other operators spoke in the session; the answerer is the second.
    const items = toFeedItems(
      [
        {
          type: 'user_input',
          user_id: 'carol@acme.dev',
          user_name: 'carol@acme.dev',
          content: 'hi',
          timestamp: Date.parse('2026-12-10T09:00:00Z'),
        },
        {
          type: 'user_input',
          user_id: 'bob@acme.dev',
          user_name: 'bob@acme.dev',
          content: 'hello',
          timestamp: Date.parse('2026-12-10T09:01:00Z'),
        },
      ],
      DEFAULT_VERBOSITY,
      { self: { id: 'alice@acme.dev' } },
    );
    const bobInFeed = items.find(item => item.author.id === 'bob@acme.dev')!.author;
    const { items: merged, rows } = withAnsweredQuestions(items, [request()], {
      id: 'alice@acme.dev',
    });
    const row = rows.get('answered:fb-1')!;
    expect(row.author.role, `log: ${log}`).toBe('operator');
    expect(row.author.operatorIndex, `log: ${log}`).toBe(bobInFeed.operatorIndex);
    // Placed after the messages that came before the answer.
    expect(
      merged.map(item => item.id),
      `log: ${log}`,
    ).toEqual([...items.map(item => item.id), 'answered:fb-1']);
    // A new operator does not take a colour already in the feed.
    const { rows: newcomer } = withAnsweredQuestions(
      items,
      [request({ respondedBy: 'dave@acme.dev' })],
      { id: 'alice@acme.dev' },
    );
    const taken = new Set(items.map(item => item.author.operatorIndex));
    expect(taken.has(newcomer.get('answered:fb-1')!.author.operatorIndex), `log: ${log}`).toBe(
      false,
    );
  });

  it('never draws an unrecorded answerer as an identified viewer', () => {
    const log = writeTestLog('answered-question-vm-unrecorded-answerer', 'respondedBy absent');
    const unrecorded = request();
    delete unrecorded.respondedBy;
    // An identified viewer (a hosted hub records every human answer): no one.
    const hosted = withAnsweredQuestions([], [unrecorded], { id: 'alice@acme.dev' });
    expect(hosted.rows.get('answered:fb-1')!.author.role, `log: ${log}`).toBe('system');
    // A viewer with no identity (a single-user daemon authenticates nobody): You.
    const single = withAnsweredQuestions([], [unrecorded], {});
    expect(single.rows.get('answered:fb-1')!.author, `log: ${log}`).toMatchObject({
      role: 'self',
      name: 'You',
    });
  });

  it('draws one row for a reframed question and its answered original', () => {
    const log = writeTestLog('answered-question-vm-reframed-one-row', 'reframed + original');
    const rows = answeredRequestsOf([
      request({ id: 'fb-original' }),
      request({
        id: 'fb-reframed',
        reframes: { inboxItemId: 'inbox-1', sessionId: 'session-1', requestId: 'fb-original' },
      }),
    ]);
    expect(
      rows.map(r => r.id),
      `log: ${log}`,
    ).toEqual(['fb-reframed']);
  });

  it('keeps the answerer’s comment beside any answer', () => {
    const log = writeTestLog('answered-question-vm-comment', 'comment');
    expect(
      answerOf(
        request({ type: 'confirmation', response: { confirmed: false }, comment: ' Not yet ' }),
      ),
      `log: ${log}`,
    ).toEqual({ text: 'Rejected', comment: 'Not yet' });
    expect(answerOf(request({ comment: '   ' })), `log: ${log}`).toEqual({ text: 'Postgres' });
  });

  it('matches the viewer by user id only, and names an operator as the feed does', () => {
    const log = writeTestLog('answered-question-vm-identity', 'id match, feed name');
    // respondedBy is a user id: an operator whose id happens to equal the
    // viewer's display name is not the viewer.
    const byName = withAnsweredQuestions([], [request({ respondedBy: 'Alice Moreau' })], {
      id: 'u-alice',
      name: 'Alice Moreau',
    });
    expect(byName.rows.get('answered:fb-1')!.author.role, `log: ${log}`).toBe('operator');
    // The feed's own rows name the user id: the row takes that name.
    const items = toFeedItems(
      [
        {
          type: 'user_input',
          user_id: 'u-bob',
          user_name: 'Bob Moreno',
          content: 'hello',
          timestamp: Date.parse('2026-12-10T09:01:00Z'),
        },
      ],
      DEFAULT_VERBOSITY,
      { self: { id: 'u-alice' } },
    );
    const named = withAnsweredQuestions(items, [request({ respondedBy: 'u-bob' })], {
      id: 'u-alice',
    });
    expect(named.rows.get('answered:fb-1')!.author, `log: ${log}`).toMatchObject({
      role: 'operator',
      id: 'u-bob',
      name: 'Bob Moreno',
    });
  });

  it('places a row of unknown time last and marks the runs again every time', () => {
    const log = writeTestLog('answered-question-vm-placement-marks', 'time 0, re-marking');
    const items = toFeedItems(
      [
        { type: 'thought', thought: 'one', timestamp: Date.parse('2026-12-10T09:00:00Z') },
        { type: 'thought', thought: 'two', timestamp: Date.parse('2026-12-10T11:00:00Z') },
      ],
      DEFAULT_VERBOSITY,
    );
    const undated = withAnsweredQuestions(items, [request({ updatedAt: 'not a time' })], {});
    expect(undated.items.at(-1)!.id, `log: ${log}`).toBe('answered:fb-1');
    // Between the two: the second agent row starts a new run after the answer.
    const between = withAnsweredQuestions(items, [request()], {});
    expect(
      between.items.map(item => item.id),
      `log: ${log}`,
    ).toEqual([items[0]!.id, 'answered:fb-1', items[1]!.id]);
    expect(between.items[2]!.showMark, `log: ${log}`).toBe(true);
    // The answer gone (a refetch): the marks are the events' own again.
    const none = withAnsweredQuestions(items, [], {});
    expect(none.items[1]!.showMark, `log: ${log}`).toBe(false);
  });
});

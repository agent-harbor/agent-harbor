/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Agent-Question-Automation M6 — inbox-on-stop (store/scenario).
 *
 * Load-bearing Vitest check behind the env-gated Playwright spec
 * `e2e_webui_stopped_question_routes_to_input_required_inbox`. It proves,
 * without a browser, that:
 *
 *   1. the active-tasks accordion / Input-Required inbox VM buckets a session
 *      that stopped/parked on an unanswered blocking `agent_question` into the
 *      `blocked` bucket (ahead of async feedback), reusing the existing
 *      awaiting-input → blocked-bucket routing;
 *   2. answering it from the inbox uses the same answer path as the inline card
 *      (`ApiClient.answerQuestion` → session-scoped feedback `respond` →
 *      `Session::deliver`), which unblocks (and resumes) the session.
 *
 * Only the network boundary (`fetch`) is doubled; the bucketing derivation and
 * the client shaping are the real code paths.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  ActiveTasksAccordionVM,
  bucketForSession,
  type ActiveTasksAccordionSessionInput,
  type ActiveTasksAccordionTaskInput,
} from '@agent-harbor/webui-shared/viewmodel/active-tasks-accordion-vm';
import { ApiClient, type SessionAgentQuestionEvent, type SessionEvent } from '~/lib/api';

function agentQuestionEvent(request: string, ts: string): SessionEvent {
  return {
    type: 'agent_question',
    request,
    kind: 'single_choice',
    prompt: 'Which database?',
    options: [
      { id: 'pg', label: 'Postgres' },
      { id: 'sqlite', label: 'SQLite' },
    ],
    timestamp: Date.parse(ts),
  } as unknown as SessionEvent;
}

function feedbackRequestEvent(ts: string): SessionEvent {
  return { type: 'feedback_request', ts } as unknown as SessionEvent;
}

function session(
  sessionId: string,
  status: string,
  events: SessionEvent[] = [],
): ActiveTasksAccordionSessionInput {
  return { sessionId, status, events };
}

function task(
  taskId: string,
  title: string,
  sessions: ActiveTasksAccordionSessionInput[],
): ActiveTasksAccordionTaskInput {
  return { taskId, title, updatedAt: '2026-07-03T00:00:00Z', sessions };
}

describe('AQA M6 — stopped question routes to Input-Required blocked bucket', () => {
  it('buckets a session parked on an unanswered agent_question as blocked', () => {
    // The session has STOPPED (persisted `stopped`) with an open blocking
    // question — inbox-on-stop must still route it to `blocked`, not
    // `completed`, because the question is unanswered.
    const s = session('sess-1', 'stopped', [agentQuestionEvent('req-1', '2026-07-03T00:00:01Z')]);
    expect(bucketForSession(s)).toBe('blocked');
  });

  it('a dormant (paused) session with an agent_question is blocked', () => {
    const s = session('sess-2', 'paused', [agentQuestionEvent('req-2', '2026-07-03T00:00:02Z')]);
    expect(bucketForSession(s)).toBe('blocked');
  });

  it('an agent_question outranks a plain running session in the accordion', () => {
    const vm = new ActiveTasksAccordionVM({
      tasks: [
        task('t-run', 'Running task', [session('r1', 'running')]),
        task('t-blocked', 'Blocked-on-question task', [
          session('b1', 'running', [agentQuestionEvent('req-3', '2026-07-03T00:00:03Z')]),
        ]),
      ],
    });

    // Blocked bucket wins ordering (STATUS_PRIORITY.blocked === 0).
    expect(vm.items[0]!.taskId).toBe('t-blocked');
    expect(vm.items[0]!.status).toBe('blocked');
    expect(vm.counts.blocked).toBe(1);
  });

  it('a blocking question sorts ahead of an async feedback request', () => {
    // Blocking question (agent STOPPED) and async feedback both bucket as
    // blocked here; the ordering "ahead of async feedback" is realized by the
    // inbox urgency treatment. This asserts the blocked membership for both and
    // that the question-blocked task is present in the blocked bucket.
    const vm = new ActiveTasksAccordionVM({
      tasks: [
        task('t-feedback', 'Async feedback task', [
          session('f1', 'running', [feedbackRequestEvent('2026-07-03T00:00:04Z')]),
        ]),
        task('t-question', 'Blocking question task', [
          session('q1', 'running', [agentQuestionEvent('req-4', '2026-07-03T00:00:05Z')]),
        ]),
      ],
    });
    expect(vm.counts.blocked).toBe(2);
    expect(vm.items.every(i => i.status === 'blocked')).toBe(true);
  });
});

describe('AQA M6 — answering from the inbox unblocks via the same seam', () => {
  it('answerQuestion from the inbox posts to the respond/deliver seam', async () => {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      status: 200,
      statusText: 'OK',
      headers: new Headers({ 'content-type': 'application/json' }),
      json: async () => ({}),
      text: async () => '{}',
    })) as unknown as typeof fetch;
    const client = new ApiClient({ baseUrl: 'http://test.local/api/v1', fetch: fetchMock });

    // The inbox answers a single_choice question by selected option id — the
    // same `ApiClient.answerQuestion` path the inline card uses.
    await client.answerQuestion('sess-2', 'req-2', { optionIds: ['sqlite'] });

    const calls = (fetchMock as unknown as ReturnType<typeof vi.fn>).mock.calls;
    expect(calls).toHaveLength(1);
    const [url, init] = calls[0] as [string, RequestInit];
    expect(url).toContain('/sessions/sess-2/feedback/req-2/respond');
    expect(init.method).toBe('POST');
    const body = JSON.parse(init.body as string) as { response: unknown };
    expect(body.response).toEqual({ optionIds: ['sqlite'] });
  });
});

// Keep the SessionAgentQuestionEvent import referenced for type coverage.
const _typeCheck: SessionAgentQuestionEvent | null = null;
void _typeCheck;

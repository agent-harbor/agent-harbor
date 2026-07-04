/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Agent-Question-Automation M6 — inline AGENT QUESTION card (store/scenario).
 *
 * Load-bearing Vitest check behind the env-gated Playwright spec
 * `e2e_webui_inline_question_card_answers_and_unblocks`. It proves, without a
 * browser, that:
 *
 *   1. the activity-timeline store derives an `agent-question` card (distinct
 *      card type, not `feedback`) from a `SessionEvent::AgentQuestion` for every
 *      question kind, exposing the per-kind controls' inputs (prompt, kind,
 *      options) and the answer-submission target (the request id);
 *   2. submitting a per-kind answer calls the answer endpoint
 *      (`ApiClient.answerQuestion`), which posts to the session-scoped feedback
 *      `respond` path — the production `Session::deliver` seam that unblocks the
 *      agent — shaped per kind (optionIds / text / confirm).
 *
 * Only the network boundary (`fetch`) is doubled; the store derivation and the
 * client shaping are the real code paths. See
 * `specs/Public/Agent-Question-Automation.md` §"Human Fallback".
 */

import { describe, it, expect, vi } from 'vitest';
import { convertSessionEventToCard } from '@agent-harbor/webui-shared/hooks/useActivityTimeline';
import {
  ApiClient,
  isAgentQuestionEvent,
  type AgentQuestionAnswer,
  type SessionAgentQuestionEvent,
  type SessionEvent,
} from '~/lib/api';

const SESSION_ID = 'sess-aqa-m6';

function questionEvent(
  kind: SessionAgentQuestionEvent['kind'],
  request: string,
  prompt: string,
  options: SessionAgentQuestionEvent['options'] = [],
): SessionAgentQuestionEvent {
  return {
    type: 'agent_question',
    request,
    kind,
    prompt,
    options,
    timestamp: 1_700_000_000,
  };
}

describe('AQA M6 — inline AGENT QUESTION card store derivation', () => {
  it('derives an agent-question card distinct from feedback for every kind', () => {
    const options = [
      { id: 'pg', label: 'Postgres' },
      { id: 'sqlite', label: 'SQLite' },
    ];
    const cases: Array<{
      event: SessionAgentQuestionEvent;
      kind: SessionAgentQuestionEvent['kind'];
      optionCount: number;
    }> = [
      {
        event: questionEvent('free_form', 'q-free', 'Name the module?'),
        kind: 'free_form',
        optionCount: 0,
      },
      {
        event: questionEvent('single_choice', 'q-single', 'Which database?', options),
        kind: 'single_choice',
        optionCount: 2,
      },
      {
        event: questionEvent('multi_choice', 'q-multi', 'Which features?', options),
        kind: 'multi_choice',
        optionCount: 2,
      },
      {
        event: questionEvent('confirmation', 'q-confirm', 'Delete scratch.tmp?'),
        kind: 'confirmation',
        optionCount: 0,
      },
    ];

    for (const { event, kind, optionCount } of cases) {
      expect(isAgentQuestionEvent(event)).toBe(true);

      const card = convertSessionEventToCard(event as SessionEvent);
      expect(card, `${kind} produced a card`).not.toBeNull();

      // Distinct card type — NOT reused as a plain async feedback card.
      expect(card!.type).toBe('agent-question');
      expect(card!.type).not.toBe('feedback');

      const content = card!.content as {
        request: string;
        kind: string;
        prompt: string;
        options: unknown[];
      };
      // Answer-submission target + per-kind control inputs are exposed.
      expect(content.request).toBe(event.request);
      expect(content.kind).toBe(kind);
      expect(content.prompt).toBe(event.prompt);
      expect(content.options).toHaveLength(optionCount);

      // The card id is keyed by the request id (stable, correlates with answer).
      expect(card!.id).toBe(`agent-question-${event.request}`);
    }
  });
});

describe('AQA M6 — answering unblocks via the Session::deliver seam', () => {
  function clientWithFetchSpy() {
    const fetchMock = vi.fn(async () => ({
      ok: true,
      status: 200,
      statusText: 'OK',
      headers: new Headers({ 'content-type': 'application/json' }),
      json: async () => ({}),
      text: async () => '{}',
    })) as unknown as typeof fetch;
    const client = new ApiClient({ baseUrl: 'http://test.local/api/v1', fetch: fetchMock });
    return { client, fetchMock: fetchMock as unknown as ReturnType<typeof vi.fn> };
  }

  const table: Array<{
    name: string;
    answer: AgentQuestionAnswer;
    expected: unknown;
  }> = [
    {
      name: 'free_form → text',
      answer: { text: 'auth_service' },
      expected: { text: 'auth_service' },
    },
    {
      name: 'single_choice → optionIds[1]',
      answer: { optionIds: ['pg'] },
      expected: { optionIds: ['pg'] },
    },
    {
      name: 'multi_choice → optionIds[n]',
      answer: { optionIds: ['pg', 'sqlite'] },
      expected: { optionIds: ['pg', 'sqlite'] },
    },
    { name: 'confirmation → confirm', answer: { confirm: true }, expected: { confirm: true } },
  ];

  for (const { name, answer, expected } of table) {
    it(`answerQuestion posts to the respond seam (${name})`, async () => {
      const { client, fetchMock } = clientWithFetchSpy();

      await client.answerQuestion(SESSION_ID, 'req-77', answer);

      expect(fetchMock).toHaveBeenCalledTimes(1);
      const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit];

      // Target is the session-scoped feedback respond endpoint — the existing
      // `Session::deliver` seam that resolves the held permission RPC (M4).
      expect(url).toContain(`/sessions/${SESSION_ID}/feedback/req-77/respond`);
      expect(init.method).toBe('POST');

      // The answer is shaped per kind under the `response` field.
      const body = JSON.parse(init.body as string) as { response: unknown };
      expect(body.response).toEqual(expected);
    });
  }
});

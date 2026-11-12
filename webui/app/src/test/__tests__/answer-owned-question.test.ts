/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 * Only fetch is substituted: the route's handler and real API client exercise
 * session ownership and the serialized answer endpoint without a live server.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { answerOwnedQuestion, sessionClosedToAnswers } from '~/lib/answer-owned-question';
import { ApiClient } from '~/lib/api';

afterEach(({ task }) => {
  const path = join(mkdtempSync(join(tmpdir(), 'ah-owner-question-')), 'result.log');
  writeFileSync(path, `${task.name}: ${task.result?.state}\n`);
  if (task.result?.state === 'fail') console.error(`Owner regression log: ${path}`);
});

describe('owner question delivery', () => {
  for (const [focus, terminal] of [
    [null, false],
    ['owner', true],
    ['other', false],
  ] as const) {
    it(`rejects unavailable owner: focus=${focus}, terminal=${terminal}`, async () => {
      const fetch = vi.fn();
      const api = new ApiClient({ baseUrl: 'http://test.local/api/v1', fetch });
      const submit = answerOwnedQuestion(
        'owner',
        () => focus,
        () => terminal,
        (session, request, answer) => api.answerQuestion(session, request, answer),
      );
      await expect(submit('q', { optionIds: ['pg'] })).rejects.toThrow('no longer available');
      expect(fetch).not.toHaveBeenCalled();
    });
  }
  // NI-OD5 (specs/Session-Activity-States.md § A question outlives its
  // agent): an open question is dismissed only by `cancelled` or `reclaimed`.
  // A stopped or interrupted session, and one whose process ended with
  // `completed`, `failed` or `finished`, still takes the answer from its
  // page, which resumes it.
  for (const status of ['stopped', 'interrupted', 'completed', 'failed', 'finished'] as const) {
    it(`delivers to an owner whose session is ${status}`, async () => {
      const fetch = vi.fn().mockResolvedValue(new Response('{}', { status: 200 }));
      const api = new ApiClient({ baseUrl: 'http://test.local/api/v1', fetch });
      const submit = answerOwnedQuestion(
        'owner',
        () => 'owner',
        () => sessionClosedToAnswers(true, status),
        (session, request, answer) => api.answerQuestion(session, request, answer),
      );
      await submit('q', { optionIds: ['pg'] });
      expect(fetch).toHaveBeenCalledOnce();
    });
  }
  for (const status of ['cancelled', 'reclaimed']) {
    it(`closes answers on ${status}`, () => {
      expect(sessionClosedToAnswers(true, status)).toBe(true);
    });
  }
  it('keeps answers open while the session is not terminal', () => {
    expect(sessionClosedToAnswers(false, 'running')).toBe(false);
  });
  it('delivers to the card owner', async () => {
    const fetch = vi.fn().mockResolvedValue(new Response('{}', { status: 200 }));
    const api = new ApiClient({ baseUrl: 'http://test.local/api/v1', fetch });
    const submit = answerOwnedQuestion(
      'owner',
      () => 'owner',
      () => false,
      (session, request, answer) => api.answerQuestion(session, request, answer),
    );
    await submit('q', { optionIds: ['pg'] });
    expect(fetch.mock.calls[0]![0]).toBe(
      'http://test.local/api/v1/sessions/owner/feedback/q/respond',
    );
    expect(JSON.parse(fetch.mock.calls[0]![1].body)).toEqual({ response: { optionIds: ['pg'] } });
  });
});

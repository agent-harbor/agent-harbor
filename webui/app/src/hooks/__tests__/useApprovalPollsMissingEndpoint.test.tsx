/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PLB-AREQ10: a hub session's daemon does not relay the approval and suggestion
 * lists, so each read answers 404. The real hooks, on fake timers, must ask once
 * and then stay silent, ask once more for the next focused session, and keep the
 * ordinary cadence for a session that answers.
 *
 * Mocks: the fetchers (an error with HTTP status 404 or an empty list); timers.
 */

import { createRoot, createSignal } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { useDomainApprovals } from '../useDomainApprovals';
import { useSudoApprovals } from '../useSudoApprovals';
import { useSuggestions } from '../useSuggestions';

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

const notFound = () => Object.assign(new Error('Session not found'), { status: 404 });

type Hook = (options: {
  sessionId: () => string | undefined;
  pollMs: number;
  fetcher: (sessionId: string) => Promise<never[]>;
}) => unknown;

const HOOKS: Array<[string, Hook]> = [
  ['sudo approvals', useSudoApprovals as unknown as Hook],
  ['domain approvals', useDomainApprovals as unknown as Hook],
  ['suggestions', useSuggestions as unknown as Hook],
];

describe.each(HOOKS)('%s over a hub session', (_name, hook) => {
  it('plb_areq10_a_404_is_asked_once_per_session_not_every_poll', async () => {
    const calls: string[] = [];
    const [sessionId, setSessionId] = createSignal<string | undefined>('hub-session-a');
    const dispose = createRoot(dispose => {
      hook({
        sessionId,
        pollMs: 2_000,
        fetcher: async id => {
          calls.push(id);
          throw notFound();
        },
      });
      return dispose;
    });

    await vi.advanceTimersByTimeAsync(60_000);
    expect(calls).toEqual(['hub-session-a']);

    setSessionId('hub-session-b');
    await vi.advanceTimersByTimeAsync(60_000);
    expect(calls).toEqual(['hub-session-a', 'hub-session-b']);
    dispose();
  });

  it('plb_areq10_a_session_that_answers_keeps_being_polled', async () => {
    const calls: string[] = [];
    const dispose = createRoot(dispose => {
      hook({
        sessionId: () => 'local-session',
        pollMs: 2_000,
        fetcher: async id => {
          calls.push(id);
          return [];
        },
      });
      return dispose;
    });
    await vi.advanceTimersByTimeAsync(60_000);
    expect(calls.length).toBeGreaterThan(3);
    dispose();
  });
});

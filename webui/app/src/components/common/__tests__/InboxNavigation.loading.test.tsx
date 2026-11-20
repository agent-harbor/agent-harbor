/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A slow or failed read of the inbox must not look like an empty inbox
 * (issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org):
 * the hub's first read took minutes, and the bell showed nothing waiting
 * meanwhile. While the first read is pending the bell says the inbox is
 * loading, and for how long; a failed read says why and offers a retry.
 *
 * The real `InboxProvider` and `InboxNavigation` run inside a real router.
 * Mocks, and why: the REST client's inbox read (no server here; the test
 * holds the read pending, fails it, or answers it, which is the behaviour
 * under test).
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InboxProvider } from '../../../contexts/InboxContext';
import { InboxNavigation, indexingText, readStatusText } from '../InboxNavigation';

const reads = vi.hoisted(() => ({ next: [] as Array<() => Promise<unknown>>, count: 0 }));

vi.mock('../../../lib/api', () => ({
  apiClient: {
    getInbox: () => {
      reads.count += 1;
      const read = reads.next.shift();
      return read ? read() : new Promise(() => {});
    },
  },
}));

afterEach(() => {
  cleanup();
  reads.next = [];
  reads.count = 0;
});

function item(id: string) {
  return {
    id: `${id}@1`,
    kind: 'blocked_question',
    session: { id, agent: 'Claude', status: 'running', label: `Fix the build (${id})` },
    priority: 'normal',
    effectivePriority: 'normal',
    position: 1,
    explanation: 'normal priority',
    enteredAt: new Date(Date.now() - 60_000).toISOString(),
  };
}

function mount() {
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() => (
          <InboxProvider>
            <InboxNavigation />
          </InboxProvider>
        )}
      />
    </MemoryRouter>
  ));
}

describe('a slow or failed inbox read is not an empty inbox', () => {
  it('a_pending_first_read_says_the_inbox_is_loading_not_that_nothing_waits', async () => {
    // The first read never answers (a cold hub).
    mount();
    expect((await screen.findByTestId('inbox-read-loading')).textContent).toContain(
      'Loading the inbox…',
    );
    fireEvent.click(screen.getByTestId('input-required-trigger'));
    const list = await screen.findByTestId('inbox-list');
    expect(list.textContent).not.toContain('Nothing waits for you.');
    expect(list.querySelector('[data-testid="inbox-read-loading-list"]')).not.toBeNull();
  });

  it('a_failed_read_says_why_and_its_retry_reads_again', async () => {
    reads.next.push(
      () => Promise.reject(new Error('the inbox could not be read: timeout')),
      () => Promise.resolve({ generatedAt: new Date().toISOString(), items: [item('s-1')] }),
    );
    mount();
    const failed = await screen.findByTestId('inbox-read-failed');
    expect(failed.textContent).toContain('The inbox could not be read');
    expect(failed.textContent).toContain('timeout');
    fireEvent.click(screen.getByTestId('inbox-retry'));
    await waitFor(() => expect(screen.queryByTestId('inbox-read-failed')).toBeNull());
    expect(reads.count).toBeGreaterThanOrEqual(2);
    await waitFor(() =>
      expect(screen.getByTestId('input-required-trigger').textContent).toMatch(/1/),
    );
  });

  it('the_status_line_counts_the_wait_and_explains_a_long_one', () => {
    const loading = { state: 'loading', sinceMs: 1_000 } as const;
    expect(readStatusText(loading, false, 1_000)?.text).toBe('Loading the inbox… 0 s');
    expect(readStatusText(loading, false, 13_500)?.text).toBe('Loading the inbox… 12 s');
    expect(readStatusText(loading, false, 13_500)?.hint).toContain('every session');
    // A quick re-read of an order already shown says nothing ...
    expect(readStatusText(loading, true, 2_000)).toBeNull();
    // ... a slow one does.
    expect(readStatusText(loading, true, 5_000)?.kind).toBe('loading');
    expect(readStatusText({ state: 'current' }, true, 5_000)).toBeNull();
    expect(readStatusText({ state: 'failed', message: 'refused' }, true, 0)?.kind).toBe('failed');
  });

  // M16: while the server builds the persisted wait state of the sessions it
  // had before it kept one, the order may be missing some of them; the bell
  // says how many, so a partial inbox never looks complete.
  it('a_partial_wait_state_says_how_many_sessions_are_not_yet_indexed', async () => {
    reads.next.push(() =>
      Promise.resolve({
        generatedAt: new Date().toISOString(),
        items: [],
        backfill: { done: 4380, total: 4612 },
        unknown: 232,
      }),
    );
    mount();
    const line = await screen.findByTestId('inbox-indexing');
    expect(line.textContent).toBe('232 sessions not yet indexed (4380/4612)');
    fireEvent.click(screen.getByTestId('input-required-trigger'));
    const list = await screen.findByTestId('inbox-list');
    expect(list.querySelector('[data-testid="inbox-indexing-list"]')).not.toBeNull();
    expect(list.textContent).not.toContain('Nothing waits for you.');
  });

  it('the_indexing_line_names_the_unknown_sessions_and_the_progress', () => {
    expect(indexingText({ backfill: null, unknown: 0 })).toBeNull();
    expect(indexingText({ backfill: null, unknown: 1 })).toBe('1 session not yet indexed');
    expect(indexingText({ backfill: { done: 10, total: 12 }, unknown: 0 })).toBe(
      'Indexing sessions… 10/12',
    );
    expect(indexingText({ backfill: { done: 1, total: 3 }, unknown: 2 })).toBe(
      '2 sessions not yet indexed (1/3)',
    );
  });
});

describe('Escape and the inbox list', () => {
  it('closing the open list consumes Escape, so the page behind does not act on it', async () => {
    mount();
    fireEvent.click(await screen.findByTestId('input-required-trigger'));
    await screen.findByTestId('inbox-list');
    let seen: KeyboardEvent | undefined;
    const behind = (e: KeyboardEvent) => (seen = e);
    document.addEventListener('keydown', behind);
    fireEvent.keyDown(document, { key: 'Escape' });
    document.removeEventListener('keydown', behind);
    await waitFor(() => expect(screen.queryByTestId('inbox-list')).toBeNull());
    expect(seen?.defaultPrevented).toBe(true);
  });

  it('with the list closed, Escape is left alone', async () => {
    mount();
    await screen.findByTestId('input-required-trigger');
    let seen: KeyboardEvent | undefined;
    const behind = (e: KeyboardEvent) => (seen = e);
    document.addEventListener('keydown', behind);
    fireEvent.keyDown(document, { key: 'Escape' });
    document.removeEventListener('keydown', behind);
    expect(seen?.defaultPrevented).toBe(false);
  });
});

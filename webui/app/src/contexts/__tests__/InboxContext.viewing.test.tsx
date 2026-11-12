/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The viewing heartbeat of the WebUI (specs/Manager-Agent.md § The evaluation
 * scheduler, "What holds an item: viewer heartbeats"; specs/REST-Service/API.md
 * § Viewing heartbeat): while a task page shows a waiting item and the tab is
 * visible, the app sends `PUT /api/v1/sessions/{id}/viewing` for the item's
 * session at once and every 20 s, so the Manager does not decide the item the
 * operator is looking at. A hidden tab sends none and sends one at once when it
 * comes back; a page whose session waits for nothing, and a page that is not a
 * task page, send none.
 *
 * The real `InboxProvider` runs inside a real router. Mocks, and why: the REST
 * client (no server here). Its inbox read answers a fixed order of two items,
 * and its heartbeat records the sessions it was sent for, which is the
 * behaviour under test; the server's half is tested against the real server in
 * `crates/ah-rest-server/tests/evaluation_scheduler_rest.rs`. The interval
 * timers are faked so 20 s pass at once; the other timers stay real.
 */

import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, useNavigate, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { InboxProvider, useInbox, type InboxContextValue } from '../InboxContext';

const sent = vi.hoisted(() => [] as string[]);

vi.mock('../../lib/api', () => ({
  apiClient: {
    getInbox: async () => ({
      generatedAt: new Date().toISOString(),
      items: ['sess-a', 'sess-b'].map((id, position) => ({
        id: `${id}@1`,
        kind: 'ended_turn',
        session: { id, agent: 'Claude', status: 'running' },
        priority: 'normal',
        effectivePriority: 'normal',
        position,
        explanation: 'normal priority',
        enteredAt: new Date(Date.now() - 60_000).toISOString(),
      })),
    }),
    putSessionViewing: async (id: string) => {
      sent.push(id);
    },
  },
}));

let hidden = false;

beforeEach(() => {
  sent.length = 0;
  hidden = false;
  // A page load restores the inbox place a previous test saved.
  window.sessionStorage.clear();
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    get: () => (hidden ? 'hidden' : 'visible'),
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

/** Moves the route, as the router does when the operator goes somewhere. */
let navigateTo: (path: string) => void = () => undefined;

async function renderInbox(): Promise<InboxContextValue> {
  const history = createMemoryHistory();
  history.set({ value: '/tasks/sess-a' });
  let captured: InboxContextValue | undefined;
  function Capture() {
    captured = useInbox();
    navigateTo = useNavigate();
    return <div data-testid="route" />;
  }
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() => (
          <InboxProvider>
            <Capture />
          </InboxProvider>
        )}
      />
    </MemoryRouter>
  ));
  await waitFor(() => expect(captured?.items().length).toBe(2));
  // From here on 20 s pass at once. `waitFor` polls on an interval, so the
  // tests below wait with `settle` instead.
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  return captured!;
}

/** Let the effects and the heartbeat's request run. */
async function settle() {
  await new Promise(resolve => setTimeout(resolve, 0));
}

function setHidden(value: boolean) {
  hidden = value;
  document.dispatchEvent(new Event('visibilitychange'));
}

describe('InboxProvider: the viewing heartbeat', () => {
  it('sends_the_shown_items_heartbeat_at_once_and_every_20_s', async () => {
    const inbox = await renderInbox();
    expect(sent).toEqual([]);
    inbox.show('sess-a');
    await settle();
    expect(sent).toEqual(['sess-a']);

    await vi.advanceTimersByTimeAsync(19_999);
    expect(sent).toEqual(['sess-a']);
    await vi.advanceTimersByTimeAsync(1);
    expect(sent).toEqual(['sess-a', 'sess-a']);

    // Another item shown instead: its heartbeat at once, and only its own.
    inbox.show('sess-b');
    await settle();
    expect(sent).toEqual(['sess-a', 'sess-a', 'sess-b']);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(sent).toEqual(['sess-a', 'sess-a', 'sess-b', 'sess-b']);
  });

  it('sends_none_from_a_hidden_tab_and_one_at_once_when_it_comes_back', async () => {
    const inbox = await renderInbox();
    inbox.show('sess-a');
    await settle();
    expect(sent).toEqual(['sess-a']);

    setHidden(true);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sent).toEqual(['sess-a']);

    setHidden(false);
    await settle();
    expect(sent).toEqual(['sess-a', 'sess-a']);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(sent).toEqual(['sess-a', 'sess-a', 'sess-a']);
  });

  it('sends_none_for_a_session_with_no_item_or_off_the_task_pages', async () => {
    const inbox = await renderInbox();
    inbox.show('sess-other');
    await settle();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sent).toEqual([]);

    inbox.show('sess-a');
    await settle();
    expect(sent).toEqual(['sess-a']);
    navigateTo('/settings');
    await settle();
    expect(inbox.current()).toBeNull();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(sent).toEqual(['sess-a']);
  });
});

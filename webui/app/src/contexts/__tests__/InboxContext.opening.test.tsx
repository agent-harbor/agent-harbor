/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ1 (specs/WebUI-Task-Details-Page.md): Next is a visibility swap. The
 * inbox names the item it is opening (`openingSessionId`) so the pages kept
 * mounted do not drop that item's page before the route reaches it. The name
 * must hold from the press until the page reports the item, and not be cleared
 * by the very press that set it: the URL still names the old item at that
 * moment, and an effect that cleared the name whenever the URL did not yet
 * include it dropped the warm page, so Next rebuilt both pages. Found by the
 * real-browser check of Next (request log of the click).
 *
 * The real `InboxProvider` runs inside a real router. Mocks, and why: the REST
 * client's inbox read (no server here; it answers a fixed order of two items).
 */

import { cleanup, fireEvent, render, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, useNavigate, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { InboxProvider, useInbox, type InboxContextValue } from '../InboxContext';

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
  },
}));

afterEach(cleanup);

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
  captured!.show('sess-a');
  return captured!;
}

describe('InboxProvider: the item being opened', () => {
  it('tdp_areq1_the_opening_item_stays_named_until_its_page_reports_it', async () => {
    const inbox = await renderInbox();
    inbox.next();
    // Synchronously, before the route has moved: still named.
    expect(inbox.openingSessionId()).toBe('sess-b');
    // ...and the next and previous answers have already moved on to the item
    // that was left, which is why the name is needed at all.
    expect(inbox.nextSessionId()).toBe('sess-a');
    // The page of the item reports itself: now it is on screen, the name goes.
    inbox.show('sess-b');
    expect(inbox.openingSessionId()).toBeNull();
  });

  it('tdp_areq1_another_page_reporting_itself_does_not_end_the_opening', async () => {
    const inbox = await renderInbox();
    inbox.next();
    expect(inbox.openingSessionId()).toBe('sess-b');
    // Another page reports itself first (the operator went somewhere else): the
    // opening item is not on its way any more once the URL is not its own.
    inbox.show('sess-other');
    expect(inbox.openingSessionId()).toBe('sess-b');
  });

  it('tdp_areq1_an_item_whose_id_only_starts_with_the_opening_one_ends_the_opening', async () => {
    const inbox = await renderInbox();
    inbox.next();
    expect(inbox.openingSessionId()).toBe('sess-b');
    // `/tasks/sess-bcd` contains `sess-b` but is another item.
    navigateTo('/tasks/sess-bcd');
    await waitFor(() => expect(inbox.openingSessionId()).toBeNull());
  });
});

describe('InboxProvider: the Alt+[ and Alt+] keys', () => {
  it('walk the inbox from a focused text field, by the physical key', async () => {
    const inbox = await renderInbox();
    const input = document.createElement('input');
    document.body.appendChild(input);
    input.focus();
    // Option+] on macOS types a quote; the key is matched on its code.
    const press = fireEvent.keyDown(input, { key: '‘', code: 'BracketRight', altKey: true });
    expect(press).toBe(false); // the default (typing) is prevented
    expect(inbox.openingSessionId()).toBe('sess-b');
    // The bare bracket no longer steps.
    fireEvent.keyDown(document.body, { key: '[', code: 'BracketLeft' });
    expect(inbox.openingSessionId()).toBe('sess-b');
    input.remove();
  });
});

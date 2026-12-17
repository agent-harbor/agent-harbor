/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VCP-M1f: "Inbox by voice" in the status bar (specs/WebUI-Task-Details-Page.md
 * TDP-AREQ21; specs/WebUI-PRD.md WCALL-AREQ6). The toggle sits after "Next in
 * inbox". It is disabled while nothing waits, but only for turning the mode
 * on: while the mode is on it stays enabled, so it can always end it. While
 * on it shows as pressed and reads "Inbox by voice: on". The bell list's
 * header carries the same toggle, mirroring it.
 *
 * The real `InboxProvider` and `StatusBarInbox` run inside a real router.
 * Mocks, and why: the REST client's inbox read (no server here), and the
 * shell's inbox-mode ViewModel, a signal and a spy, because what is under
 * test is the toggle's state and placement; the ViewModel's own decisions
 * are tested in lib/voice/calls/__tests__/inbox-mode.test.ts.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ShellCallsContext, type ShellCalls } from '../../calls/shell-calls';
import { InboxProvider } from '../../../contexts/InboxContext';
import type { InboxModeVM } from '../../../lib/voice/calls/inbox-mode';
import { StatusBarInbox } from '../InboxNavigation';

const waiting = vi.hoisted(() => ({ count: 1 }));

vi.mock('../../../lib/api', () => ({
  apiClient: {
    getInbox: async () => ({
      generatedAt: new Date().toISOString(),
      items: Array.from({ length: waiting.count }, (_, index) => ({
        id: `sess-${index}@1`,
        kind: 'blocked_question',
        session: { id: `sess-${index}`, agent: 'Claude', status: 'running', label: 'Fix it' },
        priority: 'normal',
        effectivePriority: 'normal',
        position: index + 1,
        explanation: 'normal priority',
        enteredAt: new Date().toISOString(),
      })),
    }),
  },
}));

afterEach(() => {
  cleanup();
  waiting.count = 1;
});

function mode(initiallyOn: boolean) {
  const [on, setOn] = createSignal(initiallyOn);
  const toggle = vi.fn(async () => {
    setOn(!on());
  });
  const vm: InboxModeVM = {
    on,
    busy: () => false,
    notice: () => undefined,
    toggle,
    ended: () => undefined,
  };
  return { vm, toggle };
}

async function renderBar(inboxMode: InboxModeVM | undefined) {
  const history = createMemoryHistory();
  history.set({ value: '/tasks/sess-0' });
  // Only the toggle's part of the shell's calls is read by the status bar.
  const calls = { inboxMode } as unknown as ShellCalls;
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() => (
          <ShellCallsContext.Provider value={calls}>
            <InboxProvider>
              <StatusBarInbox />
            </InboxProvider>
          </ShellCallsContext.Provider>
        )}
      />
    </MemoryRouter>
  ));
  await screen.findByTestId('inbox-next');
}

describe('Inbox by voice in the status bar (TDP-AREQ21, WCALL-AREQ6)', () => {
  it('vcp_1f_the_toggle_follows_next_in_inbox_and_turns_the_mode_on', async () => {
    const { vm, toggle } = mode(false);
    await renderBar(vm);
    await waitFor(() =>
      expect(screen.getByTestId('inbox-voice-toggle')).toHaveProperty('disabled', false),
    );
    const button = screen.getByTestId('inbox-voice-toggle');
    expect(button.getAttribute('aria-pressed')).toBe('false');
    expect(button.getAttribute('aria-label')).toBe('Inbox by voice');
    // After "Next in inbox" in the bar's order.
    const next = screen.getByTestId('inbox-next');
    expect(next.compareDocumentPosition(button) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(button);
    expect(toggle).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(button.getAttribute('aria-pressed')).toBe('true'));
    expect(button.getAttribute('aria-label')).toBe('Inbox by voice: on');
  });

  it('vcp_1f_while_nothing_waits_it_cannot_be_turned_on', async () => {
    waiting.count = 0;
    const { vm } = mode(false);
    await renderBar(vm);
    await waitFor(() =>
      expect(screen.getByTestId('inbox-voice-toggle')).toHaveProperty('disabled', true),
    );
  });

  it('vcp_1f_while_on_it_stays_enabled_to_end_the_mode_even_when_nothing_waits', async () => {
    waiting.count = 0;
    const { vm, toggle } = mode(true);
    await renderBar(vm);
    const button = await screen.findByTestId('inbox-voice-toggle');
    await waitFor(() => expect(button).toHaveProperty('disabled', false));
    expect(button.getAttribute('aria-pressed')).toBe('true');
    expect(button.getAttribute('aria-label')).toBe('Inbox by voice: on');
    fireEvent.click(button);
    expect(toggle).toHaveBeenCalledTimes(1);
  });

  it('vcp_1f_the_bell_list_header_mirrors_the_toggle', async () => {
    const { vm, toggle } = mode(false);
    await renderBar(vm);
    await waitFor(() =>
      expect(screen.getByTestId('input-required-trigger').textContent).toMatch(/1/),
    );
    fireEvent.click(screen.getByTestId('input-required-trigger'));
    const mirror = await screen.findByTestId('inbox-list-voice-toggle');
    expect(mirror.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(mirror);
    expect(toggle).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(mirror.getAttribute('aria-pressed')).toBe('true'));
    expect(screen.getByTestId('inbox-voice-toggle').getAttribute('aria-pressed')).toBe('true');
  });

  it('vcp_1f_without_the_hubs_routes_there_is_no_toggle', async () => {
    await renderBar(undefined);
    await screen.findByTestId('inbox-next');
    expect(screen.queryByTestId('inbox-voice-toggle')).toBeNull();
  });
});

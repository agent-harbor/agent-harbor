/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox item's place beside the bell (the operator, 2026-11-25): in the
 * frame's footer the item strip ("Inbox · <reason> · 1 of 3") shows only from
 * 2xl, so below it a compact "1 of 3" sits beside the bell, with the item's
 * reason in its tooltip and accessible name, and `2xl:hidden` so the two
 * never show together (specs/Design-System/WebUI/status-bar.md STAT-22).
 *
 * Mocks, and why: the inbox context (the state under test: an item reached
 * through Next, or none), so no server read is needed.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  StatusBarSlotContext,
  type StatusBarSlot,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { StatusBarInbox } from '../InboxNavigation';

const state = vi.hoisted(() => ({ arrived: true, position: { index: 1, total: 3 } as unknown }));

const item = {
  id: 's1@1',
  kind: 'blocked_question',
  session: { id: 's1', agent: 'Claude', status: 'running', label: 'Fix the build' },
  priority: 'normal',
  effectivePriority: 'normal',
  position: 1,
  explanation: 'Normal priority · agent asked a question',
  enteredAt: new Date().toISOString(),
};

vi.mock('../../../contexts/InboxContext', () => ({
  useInbox: () => ({
    items: () => [item],
    current: () => (state.position ? item : null),
    itemFor: () => item,
    position: () => state.position,
    arrivedByNavigation: () => state.arrived,
    readStatus: () => ({ state: 'current' }),
    loaded: () => true,
    localNow: () => Date.now(),
    serverNow: () => Date.now(),
    completeness: () => ({ backfill: null, unknown: 0 }),
    degraded: () => [],
    canNext: () => true,
    next: () => {},
    refresh: () => {},
    open: () => {},
    show: () => {},
  }),
}));

afterEach(cleanup);

const slot: StatusBarSlot = { element: () => null, register: () => () => {} };

function renderInbox(inFooter: boolean) {
  const history = createMemoryHistory();
  history.set({ value: '/tasks/t1' });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="*"
        component={() =>
          inFooter ? (
            <StatusBarSlotContext.Provider value={slot}>
              <StatusBarInbox />
            </StatusBarSlotContext.Provider>
          ) : (
            <StatusBarInbox />
          )
        }
      />
    </MemoryRouter>
  ));
}

describe('the inbox item position beside the bell (operator, 2026-11-25)', () => {
  it('shows "1 of 3" below 2xl in the footer while an item reached through Next is current', () => {
    state.arrived = true;
    state.position = { index: 1, total: 3 };
    renderInbox(true);
    const compact = screen.getByTestId('inbox-position-compact');
    // Complementary to the strip's `hidden 2xl:flex`: never both.
    expect(compact.className.split(/\s+/)).toContain('2xl:hidden');
    const label = screen.getByTestId('inbox-position-compact-label');
    expect(label.textContent).toBe('1 of 3');
    expect(label.className.split(/\s+/)).toContain('tabular-nums');
    expect(label.className.split(/\s+/)).toContain('text-xs');
    expect(label.getAttribute('tabindex')).toBe('0');
    expect(label.getAttribute('aria-label')).toBe(
      'Inbox item 1 of 3: Normal priority · agent asked a question',
    );
  });

  it('shows the reason in a tooltip on focus', async () => {
    state.arrived = true;
    state.position = { index: 1, total: 3 };
    renderInbox(true);
    screen.getByTestId('inbox-position-compact-label').focus();
    await waitFor(() =>
      expect(screen.getByRole('tooltip').textContent).toBe(
        'Inbox · Normal priority · agent asked a question',
      ),
    );
  });

  it('is absent when no item is current (the strip would show no "n of N")', () => {
    state.arrived = false;
    renderInbox(true);
    expect(screen.queryByTestId('inbox-position-compact')).toBeNull();
    cleanup();
    state.arrived = true;
    state.position = null;
    renderInbox(true);
    expect(screen.queryByTestId('inbox-position-compact')).toBeNull();
  });

  it('is absent outside the footer, where the strip shows at every width', () => {
    state.arrived = true;
    state.position = { index: 1, total: 3 };
    renderInbox(false);
    expect(screen.queryByTestId('inbox-position-compact')).toBeNull();
  });
});

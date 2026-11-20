/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WUI-AREQ1 guard (specs/WebUI-PRD.md; milestone M12a of the status-row plan,
 * deliverable 8): outside the task details page's cost chips and popup, no
 * surface shows a dollar value. The one other exception is the compact cost chip
 * of a task card or list row (deliverable 6, approved with the watch streams on
 * 2026-11-17): the figure alone, in the `session-cost-chip` element, with no rate
 * and no popup. So a card shows at most that one figure, and only when the list
 * item or its card stream carries a cost.
 *
 * Two parts. (1) Render: the real `SessionCard`, running and finished. A card with
 * no cost shows no `$` amount and no `/h` rate; a card with a cost shows exactly
 * one `$` amount, the chip's, and no rate. (2) Source: the status-row chips
 * (`StatusRowChips`, `status-chips-vm`) are imported by the task details page
 * only, so no card, row, inbox item or other surface can draw them by accident.
 * Negative control: the same text check run on a string that holds `$0.61` fails.
 *
 * Mocks, as in SessionCard.test.tsx and for the same reason: the context hooks,
 * router and SSE manager are replaced so the card renders alone and makes no
 * network call; the card itself is real.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import type { Session } from '../../../lib/api';
import { SessionCard } from './SessionCard';

vi.mock('../../../lib/sse-manager', () => ({
  subscribeToSession: vi.fn(() => () => {}),
  getConnectionStats: vi.fn(() => ({ activeSessions: 0, sessions: [] })),
}));
vi.mock('@solidjs/router', () => ({
  A: (props: { children?: unknown; href?: string }) => (
    <a href={props.href}>{props.children as never}</a>
  ),
}));
vi.mock('../../../contexts/SessionContext', () => ({
  useSession: () => ({
    filteredSessions: () => [],
    stopSession: vi.fn(),
    cancelSession: vi.fn(),
    selectedSessionId: () => undefined,
    setSelectedSessionId: vi.fn(),
  }),
}));
vi.mock('../../../contexts/DraftContext', () => ({ useDrafts: () => ({ drafts: () => [] }) }));
vi.mock('../../../contexts/FocusContext', () => ({
  useFocus: () => ({
    keyboardSelectedIndex: () => -1,
    setKeyboardSelectedIndex: vi.fn(),
    setSessionFocus: vi.fn(),
  }),
}));
vi.mock('../../../contexts/ToastContext', () => ({
  useToast: () => ({
    toasts: () => [],
    addToast: vi.fn(),
    addToastWithActions: vi.fn(),
    removeToast: vi.fn(),
  }),
}));

/** A dollar amount (`$0.61`, `~$1,234.56`) or a rate (`/h`). */
const MONEY = /\$\s?\d|\d\s?\/h\b/;

const session = (status: string, withCost = false): Session =>
  ({
    id: 'session-1',
    prompt: 'Test task prompt',
    status,
    createdAt: '2025-01-26T10:00:00Z',
    vcs: { repo_url: 'https://github.com/test/repo.git', branch: 'main' },
    agent: { type: 'claude-sonnet-4-5', version: '1.0.0' },
    recent_events: [],
    // The list item's compact cost (SessionListCost), absent unless the case gives one.
    ...(withCost
      ? { cost: { apiEquivalentMicroUsd: 608_200, realMicroUsd: 608_200, realApproximate: false } }
      : {}),
  }) as unknown as Session;

afterEach(cleanup);

describe('WUI-AREQ1: no dollar value on a task card except the compact chip', () => {
  it.each(['running', 'completed'])(
    'a %s card without a cost shows no dollar value and no rate',
    status => {
      render(() => <SessionCard session={session(status)} />);
      const card = screen.getByRole('article');
      expect(card.textContent!.length).toBeGreaterThan(0);
      expect(card.textContent).not.toMatch(MONEY);
      expect(screen.queryByTestId('session-cost-chip')).toBeNull();
    },
  );

  it.each(['running', 'completed'])(
    'a %s card with a cost shows the one compact chip, and no rate',
    status => {
      render(() => <SessionCard session={session(status, true)} />);
      const chip = screen.getByTestId('session-cost-chip');
      expect(chip.textContent).toBe('$0.61');
      const card = screen.getByRole('article');
      // The chip is the card's only dollar figure, and no rate is drawn.
      expect(card.textContent!.match(/\$\s?\d/g)).toHaveLength(1);
      expect(card.textContent).not.toMatch(/\d\s?\/h\b/);
    },
  );

  it('the check fails on a card that shows a figure (negative control)', () => {
    expect('Test task prompt $0.61').toMatch(MONEY);
    expect('Test task prompt ~$2.49/h').toMatch(MONEY);
  });
});

describe('the status-row chips are drawn by the task details page only', () => {
  const SRC = join(__dirname, '../../..');
  const files = (dir: string): string[] =>
    readdirSync(dir).flatMap(name => {
      const path = join(dir, name);
      if (name === 'node_modules' || name === '__tests__') return [];
      if (statSync(path).isDirectory()) return files(path);
      return /\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name) && !/\.stories\./.test(name)
        ? [path]
        : [];
    });

  it('no other module imports them', () => {
    const importers = [...files(SRC), ...files(join(SRC, '../../shared/src'))]
      .filter(path => /StatusRowChips|status-chips-vm/.test(readFileSync(path, 'utf8')))
      .map(path => relative(join(SRC, '../..'), path).split(sep).join('/'))
      .sort();
    expect(importers).toEqual([
      'app/src/pages/task-details/TaskDetailsPageView.tsx',
      'app/src/pages/task-details/services.ts',
      'app/src/pages/task-details/session-models.ts',
      'app/src/pages/task-details/task-details-page-vm.ts',
      'app/src/stories/pages/task-details-mock-services.ts',
      'app/src/viewmodel/status-chips-vm.ts',
      'shared/src/components/task-details/StatusRowChips.tsx',
    ]);
  });
});

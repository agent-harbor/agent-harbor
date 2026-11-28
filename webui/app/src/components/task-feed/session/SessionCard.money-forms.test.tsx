/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WUI-AREQ1 guard (specs/WebUI-PRD.md, amended 2026-11-25; milestone M12a of the
 * status-row plan, deliverables 6 and 8): money appears only in the allowed forms
 * (`src/test/money-forms.ts`). A task card has no popup, so its one money form is
 * the compact cost chip in subscription-equivalent dollars (the real figure,
 * `~` where approximate): no API-rate figure, no rate and no other amount.
 *
 * Two parts. (1) Render: the real `SessionCard`, running and finished. A card with
 * no cost shows no money at all; a card with a cost shows its chip, which reads the
 * subscription-equivalent figure (`~$0.41`) and not the API-rate one (`$0.61`), and
 * nothing else. (2) Source: the status-row chips and their cost popup
 * (`StatusRowChips`, `status-chips-vm`) are imported by the task details page
 * only, so no card, row, inbox item or other surface draws the popup's API-rate
 * figures by accident. Negative controls: the check reports an unlabelled amount,
 * a rate and an API-rate figure outside a popup, and accepts a labelled saving
 * and a popup's figures.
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
import { moneyForms } from '../../../test/money-forms';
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
    // A subscription-served session: the real (subscription-equivalent) figure,
    // ~$0.41, differs from the API-rate equivalent, $0.61.
    ...(withCost
      ? { cost: { apiEquivalentMicroUsd: 608_200, realMicroUsd: 412_300, realApproximate: true } }
      : {}),
  }) as unknown as Session;

afterEach(cleanup);

/** An element holding `html`, for the check's controls. */
const dom = (html: string) => {
  const element = document.createElement('div');
  element.innerHTML = html;
  return element;
};

describe('WUI-AREQ1: money on a task card only in the allowed forms', () => {
  it.each(['running', 'completed'])('a %s card without a cost shows no money', status => {
    render(() => <SessionCard session={session(status)} />);
    const card = screen.getByRole('article');
    expect(card.textContent!.length).toBeGreaterThan(0);
    expect(moneyForms(card)).toEqual({ unlabelled: [], apiRateOutsidePopup: [], chips: [] });
    expect(screen.queryByTestId('session-cost-chip')).toBeNull();
  });

  it.each(['running', 'completed'])(
    'a %s card with a cost shows the subscription-equivalent chip and no other money',
    status => {
      render(() => <SessionCard session={session(status, true)} />);
      const card = screen.getByRole('article');
      // The chip is the card's one figure, in subscription-equivalent dollars.
      expect(moneyForms(card)).toEqual({
        unlabelled: [],
        apiRateOutsidePopup: [],
        chips: ['~$0.41'],
      });
      // The API-rate equivalent has no place on a card (it has no detail popup).
      expect(card.textContent).not.toContain('$0.61');
    },
  );

  it('the check reports money in no allowed form (negative controls)', () => {
    expect(moneyForms(dom('<p>Test task prompt $0.61</p>')).unlabelled).toEqual([
      '$0.61 in "Test task prompt $0.61"',
    ]);
    expect(moneyForms(dom('<p>Spending ~$2.49/h</p><p>€3</p>')).unlabelled).toHaveLength(2);
    expect(moneyForms(dom('<p><span>API-equivalent cost</span><span>$0.61</span></p>'))).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: ['$0.61 in "API-equivalent cost$0.61"'],
      chips: [],
    });
  });

  it('the check accepts the allowed forms (positive controls)', () => {
    const allowed = dom(
      '<span data-testid="session-cost-chip">~$0.41</span>' +
        '<p><span>Saved vs API rates</span><span>~$0.20</span></p>' +
        '<div role="dialog"><p><span>API-equivalent cost</span><span>$0.61</span></p></div>',
    );
    expect(moneyForms(allowed)).toEqual({
      unlabelled: [],
      apiRateOutsidePopup: [],
      chips: ['~$0.41'],
    });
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
      'app/src/stand-ins/task-details.ts',
      'shared/src/components/task-details/StatusRowChips.tsx',
    ]);
  });
});

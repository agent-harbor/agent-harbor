/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page as rendered: the production View over the production
 * ViewModel and the stand-in services (WTA-AREQ3). Its loading, error and
 * empty states are distinct (ARENA-28, ARENA-29), its headers sort with
 * `aria-sort` (ARENA-22), and coding has a task-type filter (ARENA-21).
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import {
  CODING_RATINGS,
  RESEARCH_RATINGS,
  STAND_IN_LEADERBOARDS,
  createStandInLeaderboardServices,
  type StandInLeaderboardOptions,
} from '../../stand-ins/arena';
import { LeaderboardPageView } from '../leaderboard/LeaderboardPageView';
import {
  createLeaderboardPageVM,
  type LeaderboardPageOptions,
} from '../leaderboard/leaderboard-page-vm';
import type { LeaderboardServices } from '../leaderboard/services';

afterEach(cleanup);

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, lines: string[]): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `leaderboard-${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, `${lines.join('\n')}\n`);
  return `log: ${path}`;
}

function renderPage(
  options: LeaderboardPageOptions = {},
  services: LeaderboardServices | StandInLeaderboardOptions = {},
) {
  const resolved =
    'readLeaderboard' in services ? services : createStandInLeaderboardServices(services);
  return render(() => {
    const vm = createLeaderboardPageVM(resolved, options);
    return <LeaderboardPageView {...vm} />;
  });
}

const headerOf = (label: string) => screen.getByRole('columnheader', { name: new RegExp(label) });

describe('LeaderboardPageView', () => {
  it('a failed read shows the error banner with Retry, never the empty board', async () => {
    let fail = true;
    renderPage(
      { category: 'coding' },
      {
        readLeaderboard: async () => {
          if (fail) throw new Error('The hub answered 503');
          return STAND_IN_LEADERBOARDS.coding!;
        },
      },
    );
    const banner = await screen.findByTestId('leaderboard-error');
    const log = writeTestLog('error', [
      'services=the first read rejects, a retry succeeds, a later read rejects',
      `banner=${banner.textContent ?? ''}`,
    ]);
    expect(banner.getAttribute('role'), log).toBe('alert');
    expect(banner.textContent, log).toContain('The hub answered 503');
    expect(screen.queryByText('No battles yet'), log).toBeNull();
    expect(screen.queryByTestId('leaderboard-table')).toBeNull();

    fail = false;
    const retry = within(banner).getByRole('button', { name: 'Retry' });
    retry.focus();
    fireEvent.click(retry);
    // The banner and its focused button stay while the retry runs.
    expect(retry.isConnected, log).toBe(true);
    expect(retry.textContent, log).toBe('Retrying…');
    expect(retry.getAttribute('aria-busy'), log).toBe('true');
    expect(document.activeElement, log).toBe(retry);
    await screen.findByText(CODING_RATINGS[0]!.modelName);
    expect(screen.queryByTestId('leaderboard-error'), log).toBeNull();
    expect(screen.getAllByRole('row'), log).toHaveLength(CODING_RATINGS.length + 1);
    // The focused Retry left with the banner: the focus moves to the page heading.
    expect(document.activeElement, log).toBe(screen.getByRole('heading', { name: 'Leaderboard' }));

    // A failed later read keeps the rows under the banner, marked stale with their time.
    fail = true;
    // Away to another period and back: the return reads again, and that read fails.
    fireEvent.change(screen.getByLabelText('Period'), { target: { value: '30d' } });
    fireEvent.change(screen.getByLabelText('Period'), { target: { value: 'all' } });
    const stale = await screen.findByTestId('leaderboard-error');
    expect(stale.textContent, log).toContain(STAND_IN_LEADERBOARDS.coding!.lastUpdated);
    expect(screen.getByTestId('leaderboard-table').hasAttribute('data-stale'), log).toBe(true);
    expect(screen.getByTestId('leaderboard-stale').textContent, log).toContain(
      STAND_IN_LEADERBOARDS.coding!.lastUpdated,
    );
    // The stale rows keep their contrast: no opacity on the table or its rows.
    const table = screen.getByTestId('leaderboard-table');
    for (const element of [table, ...table.querySelectorAll('tbody, tr')]) {
      expect(element.className, log).not.toMatch(/(^|\s)opacity-/);
    }
    expect(screen.queryByText('No battles yet'), log).toBeNull();
  });

  it('shows skeleton rows while the first read runs, and the empty board only after an empty read', async () => {
    const log = writeTestLog('loading', [
      'services=a read that never answers; control: a read with no ratings',
    ]);
    renderPage({ category: 'coding' }, { pending: true });
    const table = screen.getByTestId('leaderboard-table');
    expect(table.getAttribute('aria-busy'), log).toBe('true');
    expect(table.querySelectorAll('[data-skeleton]').length, log).toBeGreaterThan(0);
    expect(screen.queryByText('No battles yet'), log).toBeNull();
    cleanup();

    // Control: a read that succeeds with no ratings is the empty board.
    renderPage({ category: 'coding' }, { empty: true });
    expect(await screen.findByText('No battles yet'), log).toBeTruthy();
    expect(screen.queryByTestId('leaderboard-error'), log).toBeNull();
  });

  it('sorts by a clicked header, which names its direction in aria-sort', async () => {
    const log = writeTestLog('sort', ['stand-in coding ratings; click Win rate twice']);
    renderPage({ category: 'coding' });
    await screen.findByText(CODING_RATINGS[0]!.modelName);
    expect(headerOf('ELO').getAttribute('aria-sort'), log).toBe('descending');
    expect(headerOf('ELO').getAttribute('scope'), log).toBe('col');
    expect(headerOf('Win rate').hasAttribute('aria-sort')).toBe(false);

    fireEvent.click(within(headerOf('Win rate')).getByRole('button'));
    expect(headerOf('Win rate').getAttribute('aria-sort')).toBe('descending');
    expect(headerOf('ELO').hasAttribute('aria-sort')).toBe(false);
    const rows = screen.getAllByRole('row').slice(1);
    const rate = (r: (typeof CODING_RATINGS)[number]) => r.wins / r.battles;
    const best = [...CODING_RATINGS].sort((a, b) => rate(b) - rate(a))[0]!;
    expect(rows[0]!.getAttribute('data-model-id')).toBe(best.modelId);
    // The row keeps its ELO rank.
    const rank = CODING_RATINGS.indexOf(best) + 1;
    expect(within(rows[0]!).getByLabelText(`Rank ${rank}`)).toBeTruthy();

    fireEvent.click(within(headerOf('Win rate')).getByRole('button'));
    expect(headerOf('Win rate').getAttribute('aria-sort')).toBe('ascending');
  });

  it('filters coding by task type; Research has its own ratings and no coding filters', async () => {
    const log = writeTestLog('filters', [
      'stand-in ratings; the coding filters, then the Research tab',
    ]);
    renderPage({ category: 'coding' });
    await screen.findByText(CODING_RATINGS[0]!.modelName);
    const taskType = screen.getByLabelText('Task type') as HTMLSelectElement;
    expect(
      [...taskType.options].map(o => o.value),
      log,
    ).toEqual(['all', 'bug-fix', 'feature', 'refactor', 'test-writing']);

    fireEvent.click(screen.getByRole('tab', { name: 'Research' }));
    expect(await screen.findByText(RESEARCH_RATINGS[0]!.modelName)).toBeTruthy();
    expect(screen.queryByLabelText('Task type')).toBeNull();
    expect(screen.queryByLabelText('Language')).toBeNull();
  });
});

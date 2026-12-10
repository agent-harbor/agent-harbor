/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page as rendered (arena-leaderboard.md ARENA-21, ARENA-22,
 * ARENA-28, ARENA-29): the production View over the production ViewModel and
 * the stand-in services, as the stories render it. A failed read is an alert
 * with Retry and never "No battles yet"; the first read shows skeleton rows;
 * headers are buttons carrying `aria-sort`; the task-type filter is coding's.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import {
  createStandInLeaderboardServices,
  type StandInLeaderboardOptions,
} from '../../../stand-ins/arena';
import { LeaderboardPageView } from '../LeaderboardPageView';
import { createLeaderboardPageVM, type LeaderboardPageOptions } from '../leaderboard-page-vm';
import type { LeaderboardServices } from '../services';

afterEach(cleanup);

function renderPage(services: LeaderboardServices, options: LeaderboardPageOptions = {}) {
  render(() => <LeaderboardPageView {...createLeaderboardPageVM(services, options)} />);
}

const standIn = (options: StandInLeaderboardOptions = {}) =>
  createStandInLeaderboardServices(options);

/** The table's body rows: the header row and skeleton rows (aria-hidden) are not among them. */
const bodyRows = () => screen.getAllByRole('row').slice(1);

const header = (name: string) => screen.getByRole('columnheader', { name });

describe('LeaderboardPageView states', () => {
  it('a failed first read shows the error banner with Retry, never the empty state', async () => {
    let reads = 0;
    const failing: LeaderboardServices = {
      readLeaderboard: () => {
        reads += 1;
        return Promise.reject(new Error('502 Bad Gateway'));
      },
    };
    renderPage(failing);
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain('could not be read');
    expect(alert.textContent).toContain('502 Bad Gateway');
    expect(screen.queryByText('No battles yet')).toBeNull();
    fireEvent.click(within(alert).getByRole('button', { name: 'Retry' }));
    await waitFor(() => expect(reads).toBe(2));
  });

  it("keeps an earlier read's rows under the banner, marked stale with their time", async () => {
    const coding = await standIn().readLeaderboard({
      category: 'coding',
      language: 'all',
      taskType: 'all',
      questionComplexity: 'all',
      researchType: 'all',
      timeRange: 'all',
    });
    let fail = false;
    const services: LeaderboardServices = {
      readLeaderboard: () =>
        fail ? Promise.reject(new Error('timed out')) : Promise.resolve(coding),
    };
    let vm!: ReturnType<typeof createLeaderboardPageVM>;
    render(() => {
      vm = createLeaderboardPageVM(services);
      return <LeaderboardPageView {...vm} />;
    });
    await waitFor(() => expect(bodyRows()).toHaveLength(coding.ratings.length));
    fail = true;
    vm.onRetry();
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain('timed out');
    expect(alert.textContent).toContain(coding.lastUpdated);
    expect(bodyRows()).toHaveLength(coding.ratings.length);
    expect(screen.getByRole('table').hasAttribute('data-stale')).toBe(true);
    expect(screen.getByText('(stale)')).toBeTruthy();
    expect(screen.getByText(`Last updated: ${coding.lastUpdated}`, { exact: false })).toBeTruthy();
  });

  it('shows skeleton rows under the headers while the first read runs', () => {
    renderPage(standIn({ pending: true }));
    const table = screen.getByRole('table');
    expect(table.getAttribute('aria-busy')).toBe('true');
    expect(table.querySelectorAll('[data-skeleton-row]').length).toBeGreaterThan(0);
    expect(bodyRows()).toHaveLength(0);
    expect(screen.queryByText('No battles yet')).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('control: a read with no ratings is the empty state, with no banner', async () => {
    renderPage(standIn({ empty: true }));
    expect(await screen.findByText('No battles yet')).toBeTruthy();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByRole('table')).toBeNull();
  });
});

describe('LeaderboardPageView sort and filters', () => {
  it('opens on ELO descending; a header click sorts by its column and keeps the ranks', async () => {
    renderPage(standIn());
    await waitFor(() => expect(bodyRows().length).toBeGreaterThan(0));
    expect(header('ELO').getAttribute('aria-sort')).toBe('descending');
    expect(header('Win rate').getAttribute('aria-sort')).toBe('none');
    expect(within(bodyRows()[0]!).getByLabelText('Rank 1')).toBeTruthy();

    fireEvent.click(within(header('Win rate')).getByRole('button'));
    expect(header('Win rate').getAttribute('aria-sort')).toBe('descending');
    expect(header('ELO').getAttribute('aria-sort')).toBe('none');
    const first = bodyRows()[0]!;
    expect(first.textContent).toContain('Qwen 3');
    expect(within(first).getByLabelText('Rank 7')).toBeTruthy();

    fireEvent.click(within(header('Win rate')).getByRole('button'));
    expect(header('Win rate').getAttribute('aria-sort')).toBe('ascending');
  });

  it('offers the task-type filter for coding only', async () => {
    renderPage(standIn());
    const select = screen.getByLabelText('Task type') as HTMLSelectElement;
    expect([...select.options].map(o => o.textContent)).toEqual([
      'All task types',
      'Bug fix',
      'Feature',
      'Refactor',
      'Test writing',
    ]);
    fireEvent.click(screen.getByRole('tab', { name: 'Chat' }));
    await waitFor(() => expect(screen.queryByLabelText('Task type')).toBeNull());
  });

  it("offers each category its own filter: chat's question complexity, research's type", async () => {
    renderPage(standIn(), { category: 'chat' });
    const optionsOf = (label: string) =>
      [...(screen.getByLabelText(label) as HTMLSelectElement).options].map(o => o.textContent);
    expect(optionsOf('Question complexity')).toEqual([
      'All complexities',
      'Simple Q&A',
      'Analysis',
      'Creative',
    ]);
    expect(screen.queryByLabelText('Research type')).toBeNull();
    expect(screen.queryByLabelText('Language')).toBeNull();

    fireEvent.click(screen.getByRole('tab', { name: 'Research' }));
    await waitFor(() => expect(screen.queryByLabelText('Research type')).not.toBeNull());
    expect(optionsOf('Research type')).toEqual([
      'All research types',
      'Literature review',
      'Technical analysis',
      'Competitive analysis',
    ]);
    expect(screen.queryByLabelText('Question complexity')).toBeNull();
    fireEvent.change(screen.getByLabelText('Research type'), {
      target: { value: 'technical-analysis' },
    });
    expect((screen.getByLabelText('Research type') as HTMLSelectElement).value).toBe(
      'technical-analysis',
    );

    fireEvent.click(screen.getByRole('tab', { name: 'Coding' }));
    await waitFor(() => expect(screen.queryByLabelText('Research type')).toBeNull());
    expect(screen.queryByLabelText('Question complexity')).toBeNull();
    expect(screen.getByLabelText('Task type')).not.toBeNull();
  });

  it("shows the Research category's ratings under its tab", async () => {
    renderPage(standIn(), { category: 'research' });
    expect(screen.getByRole('tab', { name: 'Research' }).getAttribute('aria-selected')).toBe(
      'true',
    );
    await waitFor(() => expect(bodyRows().length).toBeGreaterThan(0));
    expect(bodyRows()[0]!.textContent).toContain('Gemini Deep Research');
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pending fork (TDP-AREQ7, the operator, 2026-11-25): "When I click a
 * fork here button, the position where the fork starts should continue to
 * show an indicator "The fork will start from here". In the instructions
 * composer, the current "Fork Point" label at the top of the composer should
 * read Fork Instructions. Both indicators should have a button that can be
 * used to dismiss the potential fork. Once the fork is dismissed, the timelne
 * gets back to normal (events past the fork point are no longer dimmed) and
 * the instruction composer returns to its normal state".
 *
 * Driven through the real page VM and View: pick a point, move it, dismiss it
 * from the feed's marker, from the composer's label and with Esc.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { Suspense } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stand-ins/task-details';
import { createTaskDetailsPageVM } from '../task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../task-details/TaskDetailsPageView';

afterEach(cleanup);

function renderPage() {
  const fixture = defaultTaskDetailsFixture();
  const mock = createMockTaskDetailsServices(fixture);
  // The stand-in API is a proxy: record the two send targets through another.
  const branch = vi.fn();
  const prompt = vi.fn();
  const recorded: Record<string, ReturnType<typeof vi.fn>> = {
    branchSessionFromMoment: branch,
    promptSession: prompt,
  };
  const api = new Proxy(mock.api, {
    get(target, key, receiver) {
      const value = Reflect.get(target, key, receiver);
      const record = typeof key === 'string' ? recorded[key] : undefined;
      if (!record || typeof value !== 'function') return value;
      return (...args: unknown[]) => {
        record(...args);
        return (value as (...a: unknown[]) => unknown).apply(target, args);
      };
    },
  });
  const services = { ...mock, api };
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${fixture.taskId}` });
  render(() => (
    <StorybookProviders>
      <MemoryRouter history={history}>
        <Route
          path="/tasks/:id"
          component={() => (
            <Suspense fallback={<p>loading</p>}>
              <TaskDetailsPageView vm={createTaskDetailsPageVM(services)} />
            </Suspense>
          )}
        />
      </MemoryRouter>
    </StorybookProviders>
  ));
  return { branch, prompt, history };
}

const points = () => [
  ...document.querySelectorAll<HTMLElement>('[data-testid="branch-insertion-point"]'),
];
const markers = () => document.querySelectorAll('[data-testid="fork-marker"]');
const dimmedRows = () => document.querySelectorAll('[data-dimmed]');
const input = () => screen.getByTestId('instructions-input') as HTMLTextAreaElement;
const composer = () => screen.getByTestId('instructions-card');

/** Hovers the insertion point and clicks its "Fork here". */
async function forkAt(point: HTMLElement) {
  fireEvent.mouseEnter(point);
  const button = await waitFor(() => {
    const found = point.querySelector<HTMLElement>('[data-testid="branch-insertion-button"]');
    expect(found).not.toBeNull();
    return found!;
  });
  fireEvent.click(button);
}

async function pageWithFeed() {
  const spies = renderPage();
  await waitFor(() => expect(points().length).toBeGreaterThanOrEqual(2), { timeout: 5000 });
  return spies;
}

function expectNormal() {
  expect(markers()).toHaveLength(0);
  expect(dimmedRows()).toHaveLength(0);
  expect(composer().getAttribute('data-fork-mode')).toBe('false');
  expect(screen.queryByTestId('fork-indicator')).toBeNull();
  expect(input().placeholder).not.toBe('Continue from selected timeline moment...');
}

async function expectForkPending() {
  await waitFor(() => expect(markers()).toHaveLength(1));
  expect(markers()[0]!.textContent).toContain('Fork starts here');
  expect(dimmedRows().length).toBeGreaterThan(0);
  expect(composer().getAttribute('data-fork-mode')).toBe('true');
  expect(screen.getByTestId('fork-indicator').textContent).toContain('Fork Instructions');
  expect(input().placeholder).toBe('Continue from selected timeline moment...');
}

describe('the pending fork (TDP-AREQ7)', () => {
  it('picking a point marks it, dims what follows and puts the composer in fork mode', async () => {
    await pageWithFeed();
    expectNormal();
    await forkAt(points()[0]!);
    await expectForkPending();
    // The marker stands where the point was: it replaced the hover indicator.
    expect(points()).not.toContain(markers()[0]);
  });

  it('choosing another point moves the one marker', async () => {
    await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkPending();
    const dimmedAtFirst = dimmedRows().length;
    // The later point (the first is now the marker).
    await forkAt(points()[points().length - 1]!);
    await waitFor(() => expect(dimmedRows().length).toBeLessThan(dimmedAtFirst));
    expect(markers()).toHaveLength(1);
  });

  it("the marker's × cancels the fork: no dimming, the composer is normal and sends normally", async () => {
    const { branch, prompt } = await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkPending();
    fireEvent.click(
      within(markers()[0] as HTMLElement).getByRole('button', { name: 'Cancel the fork' }),
    );
    await waitFor(() => expectNormal());

    fireEvent.input(input(), { target: { value: 'carry on' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(prompt).toHaveBeenCalled());
    expect(branch).not.toHaveBeenCalled();
  });

  it("the composer's × cancels the fork", async () => {
    await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkPending();
    fireEvent.click(
      within(screen.getByTestId('fork-indicator')).getByRole('button', {
        name: 'Cancel the fork',
      }),
    );
    await waitFor(() => expectNormal());
    // The point offers Fork here again.
    expect(points().length).toBeGreaterThanOrEqual(2);
  });

  it('Esc in the composer cancels the fork and does not leave the page', async () => {
    const { history } = await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkPending();
    const path = history.get();
    fireEvent.keyDown(input(), { key: 'Escape' });
    await waitFor(() => expectNormal());
    expect(history.get()).toBe(path);
  });

  it('sending in fork mode forks from the point', async () => {
    const { branch, prompt } = await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkPending();
    fireEvent.input(input(), { target: { value: 'try the other way' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(branch).toHaveBeenCalled());
    expect(prompt).not.toHaveBeenCalled();
  });
});

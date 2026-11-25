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
 * Then the inline fork composer (the operator, 2026-11-25): "The original
 * spec defines that within the regular timeline, clicking fork here was
 * supposed to move the insturction card to the position where the fork
 * starts. [...] If the user scrolls the timeline in such a way that the fork
 * instructions composer would fall off the screen, it sticks to either the
 * top or the bottom of the screen [...] display the fork instructions label
 * only in this "sticked to the edge" state".
 *
 * Driven through the real page VM and View: pick a point (the card moves to
 * it), move it (the card follows with its draft, caret and focus), the label
 * while stuck, dismiss it with the label's × and with Esc (the card returns
 * to the bottom), and send.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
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
const slots = () => document.querySelectorAll<HTMLElement>('[data-testid="fork-composer-slot"]');
const dimmedRows = () => document.querySelectorAll('[data-dimmed]');
const input = () => screen.getByTestId('instructions-input') as HTMLTextAreaElement;
const composer = () => screen.getByTestId('instructions-card');
const bottomHost = () => screen.getByTestId('instructions-card-host');
const announcer = () => screen.getByTestId('fork-composer-announcer');

/** Hovers the insertion point and clicks its "Fork here". */
async function forkAt(point: HTMLElement) {
  fireEvent.mouseEnter(point);
  const button = await waitFor(() => {
    const found = point.querySelector<HTMLElement>('[data-testid="branch-insertion-button"]');
    expect(found).not.toBeNull();
    return found!;
  });
  button.focus();
  fireEvent.click(button);
}

async function pageWithFeed() {
  const spies = renderPage();
  await waitFor(() => expect(points().length).toBeGreaterThanOrEqual(2), { timeout: 5000 });
  return spies;
}

/** No fork: the card at the bottom, normal, nothing dimmed. */
function expectNormal() {
  expect(slots()).toHaveLength(0);
  expect(dimmedRows()).toHaveLength(0);
  expect(bottomHost().contains(composer())).toBe(true);
  expect(composer().getAttribute('data-fork-mode')).toBe('false');
  expect(screen.queryByTestId('fork-indicator')).toBeNull();
  expect(input().placeholder).not.toBe('Continue from selected timeline moment...');
}

/** A pending fork: the card stands in the feed at the point, the bottom slot is empty. */
async function expectForkInline() {
  await waitFor(() => expect(slots()).toHaveLength(1));
  await waitFor(() => expect(slots()[0]!.contains(composer())).toBe(true));
  expect(bottomHost().querySelector('[data-testid="instructions-card"]')).toBeNull();
  expect(dimmedRows().length).toBeGreaterThan(0);
  expect(composer().getAttribute('data-fork-mode')).toBe('true');
  // Inline, the place says it: no label.
  expect(screen.queryByTestId('fork-indicator')).toBeNull();
  expect(input().placeholder).toBe('Continue from selected timeline moment...');
}

/**
 * Lays the feed out as a browser would (jsdom has no layout): the scroller
 * from y 100 to 700, the fork point at `pointTop`, the card 160 px; then the
 * scroll the slot measures on.
 */
function layOut(pointTop: number) {
  const scroller = screen.getByTestId('activity-timeline-scroll-container');
  const point = slots()[0]!.previousElementSibling as HTMLElement;
  const rect = (top: number, height: number) =>
    ({
      top,
      bottom: top + height,
      height,
      left: 0,
      right: 800,
      width: 800,
      x: 0,
      y: top,
    }) as DOMRect;
  scroller.getBoundingClientRect = () => rect(100, 600);
  point.getBoundingClientRect = () => rect(pointTop - 8, 8);
  slots()[0]!.getBoundingClientRect = () => rect(pointTop, 160);
  fireEvent.scroll(scroller);
}

describe('the inline fork composer (TDP-AREQ7)', () => {
  it('picking a point moves the card there (the bottom slot empties), dims what follows, focuses it and says so', async () => {
    await pageWithFeed();
    expectNormal();
    await forkAt(points()[0]!);
    await expectForkInline();
    // The card replaced the point's hover indicator.
    expect(slots()[0]!.closest('[data-testid="branch-insertion-point"]')).toBeNull();
    expect(document.activeElement).toBe(input());
    await waitFor(() =>
      expect(announcer().textContent).toMatch(/^Composing a fork from \d{2}:\d{2}$/),
    );
  });

  it('choosing another point moves the one card, with its draft, caret and focus', async () => {
    await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkInline();
    const field = input();
    fireEvent.input(field, { target: { value: 'try the other way' } });
    field.focus();
    field.setSelectionRange(4, 7);
    const firstSlot = slots()[0]!;
    const dimmedAtFirst = dimmedRows().length;

    await forkAt(points()[points().length - 1]!);
    await waitFor(() => expect(dimmedRows().length).toBeLessThan(dimmedAtFirst));
    expect(slots()).toHaveLength(1);
    expect(slots()[0]).not.toBe(firstSlot);
    expect(slots()[0]!.contains(composer())).toBe(true);
    // The same field (moved, not remounted): the draft and the focus.
    expect(input()).toBe(field);
    expect(field.value).toBe('try the other way');
    expect(document.activeElement).toBe(field);
    expect([field.selectionStart, field.selectionEnd]).toEqual([4, 7]);
  });

  it('the move back to the bottom keeps the draft, the caret and the focus', async () => {
    await pageWithFeed();
    const field = input();
    fireEvent.input(field, { target: { value: 'keep this draft' } });
    await forkAt(points()[0]!);
    await expectForkInline();
    field.focus();
    field.setSelectionRange(5, 9);
    // Esc returns it to the bottom: the caret and the focus come along.
    fireEvent.keyDown(field, { key: 'Escape' });
    await waitFor(() => expectNormal());
    expect(input()).toBe(field);
    expect(field.value).toBe('keep this draft');
    expect(document.activeElement).toBe(field);
    expect([field.selectionStart, field.selectionEnd]).toEqual([5, 9]);
  });

  it('the label shows only while stuck: top (point above) and bottom (below), with the direction; inline again it goes', async () => {
    await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkInline();

    layOut(-400);
    await waitFor(() => expect(slots()[0]!.getAttribute('data-edge')).toBe('top'));
    const strip = screen.getByTestId('fork-indicator');
    expect(strip.textContent).toMatch(/Fork Instructions· from \d{2}:\d{2}↑/);
    expect(screen.getByTestId('fork-direction').textContent).toBe('↑');

    layOut(1200);
    await waitFor(() => expect(screen.getByTestId('fork-direction').textContent).toBe('↓'));
    expect(slots()[0]!.getAttribute('data-edge')).toBe('bottom');

    layOut(300);
    await waitFor(() => expect(screen.queryByTestId('fork-indicator')).toBeNull());
    expect(slots()[0]!.getAttribute('data-edge')).toBe('inline');
  });

  it("the stuck label's × cancels the fork: the card returns to the bottom, normal, and sends normally", async () => {
    const { branch, prompt } = await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkInline();
    layOut(-400);
    const dismiss = await screen.findByRole('button', { name: 'Cancel the fork' });
    dismiss.focus();
    fireEvent.click(dismiss);
    await waitFor(() => expectNormal());
    // The × went with the label: focus stays in the composer, on its field.
    expect(document.activeElement).toBe(input());
    await waitFor(() =>
      expect(announcer().textContent).toBe('Fork cancelled: the composer is back at the bottom'),
    );
    // The point offers Fork here again.
    expect(points().length).toBeGreaterThanOrEqual(2);

    fireEvent.input(input(), { target: { value: 'carry on' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(prompt).toHaveBeenCalled());
    expect(branch).not.toHaveBeenCalled();
  });

  it("the inline card's × cancels the fork: the card returns to the bottom with its draft and focus", async () => {
    await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkInline();
    const field = input();
    fireEvent.input(field, { target: { value: 'half a thought' } });
    const dismiss = screen.getByTestId('fork-inline-dismiss');
    expect(dismiss.getAttribute('aria-label')).toBe('Cancel the fork');
    expect(slots()[0]!.contains(dismiss)).toBe(true);
    dismiss.focus();
    fireEvent.click(dismiss);
    await waitFor(() => expectNormal());
    expect(input()).toBe(field);
    expect(field.value).toBe('half a thought');
    expect(document.activeElement).toBe(field);
  });

  it('Esc in the composer cancels the fork and does not leave the page', async () => {
    const { history } = await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkInline();
    const path = history.get();
    fireEvent.keyDown(input(), { key: 'Escape' });
    await waitFor(() => expectNormal());
    expect(history.get()).toBe(path);
  });

  it('sending in fork mode forks from the point', async () => {
    const { branch, prompt } = await pageWithFeed();
    await forkAt(points()[0]!);
    await expectForkInline();
    fireEvent.input(input(), { target: { value: 'try the other way' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    await waitFor(() => expect(branch).toHaveBeenCalled());
    expect(prompt).not.toHaveBeenCalled();
  });
});

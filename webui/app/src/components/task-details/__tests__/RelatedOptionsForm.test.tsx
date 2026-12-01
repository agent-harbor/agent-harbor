/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Related options in the question form (specs/Agent-Feedback.md § "Related
 * options"): an unavailable option stays focusable with its reason and a
 * **Choose …** link; a cleared choice shows "Cleared: needs …" with Undo; a
 * follow-up question appears one level deep; two questions are a matrix when
 * it fits and the window is at least 600 px wide; and Submit sends
 * `{ answers }`.
 *
 * The one stand-in is the layout width: jsdom lays nothing out, so every box
 * measures 0 px. The matrix tests give the form a width by stubbing
 * `getBoundingClientRect` and set the window's width, which is exactly the
 * input the "drawn only when it fits" rule reads; everything else is the real
 * component over the real rules.
 */

import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import { relatedOptionsExample } from '../../../stories/fixtures/feedback';
import { FeedbackResponse } from '../FeedbackResponse';

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function renderRequest(item: FeedbackResponseItem) {
  const onRespond = vi.fn();
  render(() => (
    <FeedbackResponse
      feedbackId={item.id}
      taskId={item.taskId}
      feedbackType={item.type}
      question={item.question}
      questions={item.questions!}
      onRespond={onRespond}
    />
  ));
  return { onRespond };
}

/** Give every box `width` px and the window `windowWidth` px. */
function layout(width: number, windowWidth: number) {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    width,
    height: 100,
    top: 0,
    left: 0,
    right: width,
    bottom: 100,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  } as DOMRect);
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: windowWidth });
}

const tree = () => relatedOptionsExample('tree', 'session-1');
const matrix = () => relatedOptionsExample('matrix', 'session-1');
const radio = (name: string) => screen.getByRole('radio', { name }) as HTMLInputElement;

describe('a tree of related questions', () => {
  it('marks an option whose requirement is unmet unavailable but focusable, with its reason', () => {
    renderRequest(tree());
    // Store opens once Scope is answered; "On the hub" then needs the other Scope.
    fireEvent.click(radio('Per run'));
    const hub = radio('On the hub');
    expect(hub.getAttribute('aria-disabled')).toBe('true');
    expect(hub.disabled).toBe(false);
    hub.focus();
    expect(document.activeElement).toBe(hub);
    const option = hub.closest('[data-testid="related-option"]') as HTMLElement;
    expect(within(option).getByTestId('related-option-reason').textContent).toContain(
      'needs Scope: Fleet-wide',
    );
    // Choosing it does nothing.
    fireEvent.click(hub);
    expect(hub.checked).toBe(false);
  });

  it('makes the required choice from the Choose link', () => {
    renderRequest(tree());
    fireEvent.click(radio('Per run'));
    fireEvent.click(screen.getByRole('button', { name: 'Choose Scope: Fleet-wide' }));
    expect(radio('Fleet-wide').checked).toBe(true);
    expect(radio('On the hub').getAttribute('aria-disabled')).toBeNull();
  });

  it('reveals a follow-up question one level deep', () => {
    renderRequest(tree());
    const headers = () =>
      screen.getAllByTestId('related-question').map(el => el.getAttribute('data-header'));
    // Store has no option available until Scope is answered.
    expect(headers()).toEqual(['Scope']);
    fireEvent.click(radio('Fleet-wide'));
    expect(headers()).toEqual(['Scope', 'Store']);
    fireEvent.click(radio('On the hub'));
    expect(headers()).toEqual(['Scope', 'Store', 'Reset']);
  });

  it('clears a choice whose requirement stops holding, with Undo until the next change', () => {
    renderRequest(tree());
    fireEvent.click(radio('Per run'));
    fireEvent.click(radio('In the RunSpec'));
    fireEvent.click(radio('Fleet-wide'));
    expect(radio('In the RunSpec').checked).toBe(false);
    expect(screen.getByTestId('related-cleared').textContent).toContain(
      'Cleared: needs Scope: Per run',
    );
    fireEvent.click(screen.getByTestId('related-undo'));
    expect(radio('Per run').checked).toBe(true);
    expect(radio('In the RunSpec').checked).toBe(true);
    expect(screen.queryByTestId('related-cleared')).toBeNull();
  });

  it('submits the chosen labels per header', () => {
    const { onRespond } = renderRequest(tree());
    const submit = screen.getByTestId('feedback-response-submit') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(radio('Per run'));
    fireEvent.click(radio('In the RunSpec'));
    fireEvent.click(submit);
    expect(onRespond).toHaveBeenCalledWith('fb-related-tree', {
      answers: { Scope: ['Per run'], Store: ['In the RunSpec'] },
    });
  });
});

describe('a matrix of two questions', () => {
  it('draws rows by columns, each cell named "<row> × <column>", unavailable cells greyed', () => {
    layout(800, 1280);
    renderRequest(matrix());
    const grid = screen.getByTestId('related-matrix');
    const cells = within(grid).getAllByTestId('related-matrix-cell');
    expect(cells.map(cell => cell.getAttribute('aria-label'))).toEqual([
      'SQLite × On the laptop',
      'SQLite × On the hub',
      'SQLite × Managed cloud',
      'Postgres × On the laptop',
      'Postgres × On the hub',
      'Postgres × Managed cloud',
      'Redis × On the laptop',
      'Redis × On the hub',
      'Redis × Managed cloud',
    ]);
    expect(cells.map(cell => cell.getAttribute('data-available'))).toEqual([
      'true',
      'false',
      'false',
      'false',
      'true',
      'true',
      'true',
      'true',
      'false',
    ]);
  });

  it('moves with the arrow keys, skipping cells that cannot be chosen, and chooses both answers', () => {
    layout(800, 1280);
    const { onRespond } = renderRequest(matrix());
    const cell = (name: string) => screen.getByRole('button', { name });
    const start = cell('SQLite × On the laptop');
    expect(start.tabIndex).toBe(0);
    start.focus();
    fireEvent.keyDown(start, { key: 'ArrowDown' });
    // Postgres × On the laptop cannot be chosen: the focus lands on Redis's.
    expect(document.activeElement).toBe(cell('Redis × On the laptop'));
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowRight' });
    expect(document.activeElement).toBe(cell('Redis × On the hub'));
    fireEvent.click(document.activeElement!);
    expect(cell('Redis × On the hub').getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(screen.getByTestId('feedback-response-submit'));
    expect(onRespond).toHaveBeenCalledWith('fb-related-matrix', {
      answers: { Database: ['Redis'], Deploy: ['On the hub'] },
    });
  });

  it('asks the two questions in order below 600 px, and when the grid does not fit', () => {
    layout(800, 390);
    renderRequest(matrix());
    expect(screen.queryByTestId('related-matrix')).toBeNull();
    const headers = () => screen.getAllByTestId('related-question').map(el => el.dataset['header']);
    expect(headers()).toEqual(['Database']);
    fireEvent.click(radio('Postgres'));
    expect(headers()).toEqual(['Database', 'Deploy']);
    expect(radio('On the laptop').getAttribute('aria-disabled')).toBe('true');
    cleanup();
    layout(300, 1280);
    renderRequest(matrix());
    expect(screen.queryByTestId('related-matrix')).toBeNull();
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's search (the operator, 2026-11-19): a box whose completions
 * drop down under it as the operator types, over an injected service; the
 * arrows move, Enter opens, Escape closes. No modal.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TopBarSearch } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { createStandInSearch } from '../../../stories/fixtures/search';

afterEach(cleanup);

function setup(complete = createStandInSearch({ delayMs: 0 })) {
  const onSelect = vi.fn();
  render(() => <TopBarSearch complete={complete} onSelect={onSelect} debounceMs={0} />);
  const input = screen.getByTestId('top-bar-search-input') as HTMLInputElement;
  const type = (text: string) => fireEvent.input(input, { target: { value: text } });
  return { input, type, onSelect };
}

describe('TopBarSearch', () => {
  it('drops its completions down under the box as the operator types', async () => {
    const { input, type } = setup();
    expect(screen.queryByTestId('top-bar-search-results')).toBeNull();
    type('auth');
    const list = await screen.findByTestId('top-bar-search-results');
    await waitFor(() => expect(screen.getAllByTestId('top-bar-search-result').length).toBe(4));
    expect(list.className).toContain('absolute');
    expect(list.className).toContain('top-full');
    expect(list.className).not.toContain('inset-0');
    expect(input.getAttribute('aria-expanded')).toBe('true');
    expect(document.querySelector('[role="dialog"]')).toBeNull();
  });

  it('moves with the arrows, opens with Enter, closes with Escape', async () => {
    const { input, type, onSelect } = setup();
    type('auth');
    await waitFor(() => expect(screen.getAllByTestId('top-bar-search-result').length).toBe(4));
    const options = () => screen.getAllByRole('option');
    expect(options()[0]!.getAttribute('aria-selected')).toBe('true');
    fireEvent.keyDown(input, { key: 'ArrowDown' });
    expect(options()[1]!.getAttribute('aria-selected')).toBe('true');
    expect(input.getAttribute('aria-activedescendant')).toBe(options()[1]!.id);
    fireEvent.keyDown(input, { key: 'ArrowUp' });
    fireEvent.keyDown(input, { key: 'ArrowUp' });
    expect(options()[3]!.getAttribute('aria-selected')).toBe('true');
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(onSelect).toHaveBeenCalledWith(expect.objectContaining({ kind: 'task' }));
    expect(screen.queryByTestId('top-bar-search-results')).toBeNull();

    type('oauth2');
    await screen.findByTestId('top-bar-search-results');
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByTestId('top-bar-search-results')).toBeNull();
  });

  it('closes on Tab, letting the focus move on, and when the box loses the focus', async () => {
    const { input, type } = setup();
    type('auth');
    await waitFor(() => expect(screen.getAllByTestId('top-bar-search-result').length).toBe(4));
    const tab = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    input.dispatchEvent(tab);
    expect(tab.defaultPrevented).toBe(false);
    expect(screen.queryByTestId('top-bar-search-results')).toBeNull();

    type('oauth2');
    await screen.findByTestId('top-bar-search-results');
    fireEvent.blur(input);
    expect(screen.queryByTestId('top-bar-search-results')).toBeNull();
  });

  it('says when nothing matches, and when the service fails', async () => {
    const { type } = setup();
    type('zebra');
    await waitFor(() =>
      expect(screen.getByTestId('top-bar-search-results').textContent).toContain('No matches'),
    );
    cleanup();
    const failing = setup(createStandInSearch({ delayMs: 0, failing: 'index rebuilding' }));
    failing.type('auth');
    await waitFor(() =>
      expect(screen.getByRole('alert').textContent).toContain('index rebuilding'),
    );
  });

  it('keeps only the answer of the last query', async () => {
    let resolveFirst: (value: { id: string; title: string }[]) => void = () => undefined;
    const complete = vi.fn((query: string) =>
      query === 'a'
        ? new Promise<{ id: string; title: string }[]>(resolve => (resolveFirst = resolve))
        : Promise.resolve([{ id: 'second', title: 'Second' }]),
    );
    const { type } = setup(complete);
    type('a');
    await waitFor(() => expect(complete).toHaveBeenCalledWith('a'));
    type('ab');
    await waitFor(() => expect(screen.getAllByRole('option')[0]!.textContent).toContain('Second'));
    resolveFirst([{ id: 'first', title: 'First' }]);
    await Promise.resolve();
    expect(screen.getAllByRole('option')).toHaveLength(1);
    expect(screen.getByRole('option').textContent).toContain('Second');
  });
});

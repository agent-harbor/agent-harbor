/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal } from 'solid-js';
import { fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ChangesTabBar } from '../ChangesTabBar';
import { sidebarTabs, type SidebarTabId } from '../changes-vm';

const tabs = sidebarTabs({ keepImplementationDetails: true });
const counts: Partial<Record<SidebarTabId, number>> = { areqs: 3, tests: 12 };

function renderBar() {
  const [current, setCurrent] = createSignal<SidebarTabId>('areqs');
  render(() => (
    <ChangesTabBar
      tabs={tabs}
      current={current()}
      count={id => counts[id] ?? 0}
      onSelect={setCurrent}
    />
  ));
  return { current };
}

/** jsdom lays nothing out: make every element's content wider than its box, or not. */
function overflow(on: boolean) {
  Object.defineProperty(HTMLElement.prototype, 'scrollWidth', {
    configurable: true,
    get: () => (on ? 400 : 0),
  });
}

afterEach(() => {
  delete (HTMLElement.prototype as { scrollWidth?: number }).scrollWidth;
});

describe('ChangesTabBar', () => {
  it('is a tablist with roving focus: the arrow keys, Home and End select a tab', () => {
    const { current } = renderBar();
    const bar = screen.getByTestId('changes-tab-bar');
    expect(bar.dataset['form']).toBe('tabs');
    const reqs = screen.getByTestId('changes-tab-areqs');
    expect(reqs.getAttribute('tabindex')).toBe('0');
    expect(screen.getByTestId('changes-tab-spec').getAttribute('tabindex')).toBe('-1');
    fireEvent.keyDown(reqs, { key: 'ArrowRight' });
    expect(current()).toBe('spec');
    expect(document.activeElement).toBe(screen.getByTestId('changes-tab-spec'));
    fireEvent.keyDown(document.activeElement!, { key: 'End' });
    expect(current()).toBe('code');
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowRight' });
    expect(current()).toBe('areqs');
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowLeft' });
    expect(current()).toBe('code');
  });

  it('never scrolls: where even the short labels overflow it becomes a select', () => {
    overflow(true);
    const { current } = renderBar();
    expect(screen.getByTestId('changes-tab-bar').dataset['form']).toBe('compact');
    // The tabs stay laid out to be measured, but hidden from everyone.
    const list = screen.getByRole('tablist', { hidden: true });
    expect(list.getAttribute('aria-hidden')).toBe('true');
    expect(list.className).not.toMatch(/overflow-x-auto/);
    expect(screen.queryByTestId('changes-tab-scroll-end')).toBeNull();

    const select = screen.getByTestId('changes-tab-select');
    expect(select.getAttribute('aria-haspopup')).toBe('listbox');
    expect(select.getAttribute('aria-expanded')).toBe('false');
    expect(select.textContent).toContain('Requirements');
    expect(select.textContent).toContain('3');

    fireEvent.click(select);
    expect(select.getAttribute('aria-expanded')).toBe('true');
    const listbox = screen.getByTestId('changes-tab-listbox');
    expect(listbox.getAttribute('role')).toBe('listbox');
    expect(listbox.className).toContain('popup-surface');
    const options = screen.getAllByRole('option');
    expect(options.map(o => o.textContent)).toEqual([
      '✓Requirements3',
      'Specs',
      'Implementation Details',
      'Tests12',
      'Code',
    ]);
    expect(options[0]!.getAttribute('aria-selected')).toBe('true');
    expect(options[0]!.className).toContain('popup-item');

    fireEvent.keyDown(listbox, { key: 'ArrowDown' });
    fireEvent.keyDown(listbox, { key: 'ArrowDown' });
    fireEvent.keyDown(listbox, { key: 'ArrowDown' });
    expect(listbox.getAttribute('aria-activedescendant')).toBe('changes-tab-option-tests');
    fireEvent.keyDown(listbox, { key: 'Enter' });
    expect(current()).toBe('tests');
    expect(screen.queryByTestId('changes-tab-listbox')).toBeNull();
    expect(document.activeElement).toBe(select);
    expect(select.textContent).toContain('Tests');

    // Escape closes without choosing.
    fireEvent.keyDown(select, { key: 'ArrowDown' });
    fireEvent.keyDown(screen.getByTestId('changes-tab-listbox'), { key: 'Escape' });
    expect(screen.queryByTestId('changes-tab-listbox')).toBeNull();
    expect(current()).toBe('tests');
  });
});

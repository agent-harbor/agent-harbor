/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The compact filter pill keeps a real native select: it is labelled, it is
 * found by its test id and id, it shows the chosen option, and choosing an
 * option reports the value. The indicator and chevron are decoration, hidden
 * from the accessibility tree.
 *
 * Mocks: none.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { FilterSelect } from '../FilterSelect';

afterEach(cleanup);

describe('FilterSelect', () => {
  it('dashboard_filter_pill_is_a_labelled_native_select_that_reports_the_chosen_value', () => {
    const onChange = vi.fn();
    render(() => (
      <FilterSelect
        id="status-filter"
        testId="status-filter"
        ariaLabel="Filter sessions by status"
        value="running"
        onChange={onChange}
        indicator={<span data-testid="dot" />}
      >
        <option value="">All status</option>
        <option value="running">Running</option>
      </FilterSelect>
    ));
    const select = screen.getByLabelText('Filter sessions by status') as HTMLSelectElement;
    expect(select.tagName).toBe('SELECT');
    expect(select.id).toBe('status-filter');
    expect(screen.getByTestId('status-filter')).toBe(select);
    expect(select.value).toBe('running');
    fireEvent.input(select, { target: { value: '' } });
    expect(onChange).toHaveBeenCalledWith('');
  });

  it('dashboard_filter_pill_indicator_is_decoration_for_assistive_technology', () => {
    render(() => (
      <FilterSelect
        testId="repo-filter"
        ariaLabel="Filter by repository"
        value=""
        onChange={() => {}}
        indicator={<span>R</span>}
      >
        <option value="">All</option>
      </FilterSelect>
    ));
    const select = screen.getByTestId('repo-filter');
    // Everything in the pill that is not the select is hidden from assistive
    // technology; the chevron is the select's own (app.css), not an element.
    const hidden = select.parentElement!.querySelectorAll('[aria-hidden="true"]');
    expect(hidden.length).toBe(1);
    expect(select.parentElement!.querySelector('svg')).toBeNull();
  });

  it('dashboard_filter_pill_is_28px_sans_and_marks_an_active_filter', () => {
    render(() => (
      <FilterSelect
        testId="status-filter"
        ariaLabel="Filter by status"
        value="running"
        active
        onChange={() => {}}
      >
        <option value="running">Running</option>
      </FilterSelect>
    ));
    const select = screen.getByTestId('status-filter');
    expect(select.classList).toContain('h-7');
    expect(select.classList).toContain('text-xs');
    expect(select.classList).not.toContain('font-mono');
    expect(select.getAttribute('data-active')).toBe('true');
    expect(select.style.borderColor).toBe('var(--brand-primary)');
  });
});

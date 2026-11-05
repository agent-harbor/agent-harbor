/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ5 (specs/WebUI-Task-Details-Page.md): the priority light in the top
 * bar. The operator: "The priority can be visualized as some kind of light
 * indicator (with multiple upward pointing chevrons) to indicate the priority.
 * Clicking on it brings a menu to set the priority."
 *
 * The real component renders in jsdom; nothing is mocked. The change callback
 * is a plain function the test supplies, as the inbox context supplies it in
 * the app.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';

import { PriorityLight } from '../PriorityLight';

afterEach(cleanup);

const button = () => screen.getByRole('button', { name: /^Priority:/ });

describe('PriorityLight', () => {
  it('tdp_areq5_names_the_level_and_draws_three_chevrons_with_the_lit_count', () => {
    render(() => <PriorityLight priority="high" onChange={async level => level} />);
    expect(button().getAttribute('aria-label')).toBe('Priority: high');
    expect(button().getAttribute('aria-haspopup')).toBe('menu');
    expect(button().getAttribute('aria-expanded')).toBe('false');
    const chevrons = button().querySelectorAll('[data-chevron]');
    expect(chevrons).toHaveLength(3);
    expect(button().querySelectorAll('[data-chevron][data-lit="true"]')).toHaveLength(2);
    expect(button().getAttribute('data-tone')).toBe('high');
  });

  it('tdp_areq5_priority_menu_roles_keyboard_and_change', async () => {
    const onChange = vi.fn(async (level: string) => level);
    render(() => <PriorityLight priority="normal" onChange={onChange as never} />);

    fireEvent.click(button());
    const menu = screen.getByRole('menu', { name: 'Priority' });
    const items = within(menu).getAllByRole('menuitemradio');
    expect(items.map(item => item.textContent?.trim())).toEqual([
      expect.stringContaining('Urgent'),
      expect.stringContaining('High'),
      expect.stringContaining('Normal'),
      expect.stringContaining('Low'),
    ]);
    // The current level is checked.
    expect(items.map(item => item.getAttribute('aria-checked'))).toEqual([
      'false',
      'false',
      'true',
      'false',
    ]);

    // Keyboard: arrows move, Enter chooses.
    fireEvent.keyDown(menu, { key: 'ArrowUp' });
    fireEvent.keyDown(document.activeElement ?? menu, { key: 'Enter' });
    await waitFor(() => expect(onChange).toHaveBeenCalledWith('high'));
    await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
  });

  it('tdp_areq5_escape_closes_and_returns_focus_to_the_light', () => {
    render(() => <PriorityLight priority="low" onChange={async level => level} />);
    fireEvent.click(button());
    expect(screen.getByRole('menu')).toBeTruthy();
    fireEvent.keyDown(screen.getByRole('menu'), { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(button());
  });

  it('tdp_areq5_a_failed_change_shows_the_error_and_keeps_the_old_level', async () => {
    const onChange = vi.fn(async () => {
      throw new Error('server said no');
    });
    render(() => <PriorityLight priority="normal" onChange={onChange as never} />);
    fireEvent.click(button());
    fireEvent.click(screen.getByRole('menuitemradio', { name: /Urgent/ }));
    expect((await screen.findByRole('alert')).textContent).toContain('server said no');
    expect(button().getAttribute('aria-label')).toBe('Priority: normal');
  });

  it('tdp_areq5_choosing_the_current_level_changes_nothing', () => {
    const onChange = vi.fn(async (level: string) => level);
    render(() => <PriorityLight priority="normal" onChange={onChange as never} />);
    fireEvent.click(button());
    fireEvent.click(screen.getByRole('menuitemradio', { name: /Normal/ }));
    expect(onChange).not.toHaveBeenCalled();
  });
});

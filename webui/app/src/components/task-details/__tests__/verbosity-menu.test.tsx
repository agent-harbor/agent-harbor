/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The verbosity knob as a popup on the view switch's GUI choice
 * (specs/Activity-Feed-Presentation.md AFP-AREQ4, the operator 2026-11-21).
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { VerbosityMenuButton } from '../VerbosityControl';

afterEach(() => cleanup());

function mount(options: { guiShown?: boolean } = {}) {
  const onSave = vi.fn();
  const onShowGui = vi.fn();
  const [level, setLevel] = createSignal<Verbosity>(1);
  const [saved, setSaved] = createSignal<Verbosity>(1);
  render(() => (
    <VerbosityMenuButton
      level={level()}
      saved={saved()}
      onChange={setLevel}
      onSave={() => {
        onSave();
        setSaved(level());
      }}
      guiShown={options.guiShown ?? true}
      onShowGui={onShowGui}
    />
  ));
  return { level, saved, onSave, onShowGui };
}

const menu = () => screen.queryByTestId('activity-verbosity-menu');

describe('the verbosity menu', () => {
  it('opens from the glyph with the four levels, the current one checked, and its key', () => {
    mount();
    const button = screen.getByTestId('activity-verbosity');
    expect(button.getAttribute('aria-haspopup')).toBe('menu');
    expect(menu()).toBeNull();
    fireEvent.click(button);
    expect(button.getAttribute('aria-expanded')).toBe('true');
    const radios = screen.getAllByRole('menuitemradio');
    expect(radios).toHaveLength(4);
    expect(radios.map(r => r.getAttribute('aria-checked'))).toEqual([
      'false',
      'true',
      'false',
      'false',
    ]);
    expect(radios[0]!.textContent).toContain('Summary');
    expect(radios[3]!.textContent).toContain('Everything');
    // Each level says what it shows.
    expect(radios[2]!.textContent).toContain('Every tool call on its own row');
    expect(screen.getByTestId('activity-verbosity-key').textContent).toMatch(/V cycles/);
    // The current level has the focus.
    expect(document.activeElement).toBe(radios[1]);
  });

  it('chooses a level, then saves it as the default', () => {
    const state = mount();
    fireEvent.click(screen.getByTestId('activity-verbosity'));
    expect(screen.getByTestId('activity-verbosity-save').getAttribute('aria-disabled')).toBe(
      'true',
    );
    fireEvent.click(screen.getByTestId('activity-verbosity-level-3'));
    expect(state.level()).toBe(3);
    expect(menu()).toBeNull();
    expect(state.onShowGui).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('activity-verbosity'));
    fireEvent.click(screen.getByTestId('activity-verbosity-save'));
    expect(state.onSave).toHaveBeenCalledOnce();
    expect(state.saved()).toBe(3);
  });

  it('switches to GUI when a level is chosen from another view', () => {
    const state = mount({ guiShown: false });
    fireEvent.click(screen.getByTestId('activity-verbosity'));
    fireEvent.click(screen.getByTestId('activity-verbosity-level-0'));
    expect(state.onShowGui).toHaveBeenCalledOnce();
    expect(state.level()).toBe(0);
  });

  it('is driven from the keyboard: arrows open and move, Esc closes', () => {
    mount();
    const button = screen.getByTestId('activity-verbosity');
    button.focus();
    fireEvent.keyDown(button, { key: 'ArrowDown' });
    expect(menu()).toBeTruthy();
    const radios = screen.getAllByRole('menuitemradio');
    fireEvent.keyDown(menu()!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(radios[2]);
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(button);
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI style control on the view switch's GUI choice
 * (specs/Design-System/WebUI/activity-feed-gui.md FST-B-25, FST-B-43): the
 * style's initial in a box; its popup lists the four styles, saves one as
 * the default, and from another view switches to GUI.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';

import { GuiStyleMenuButton } from '../GuiStyleControl';

afterEach(() => cleanup());

function mount(options: { guiShown?: boolean } = {}) {
  const onSave = vi.fn();
  const onShowGui = vi.fn();
  const [level, setLevel] = createSignal<Verbosity>(1);
  const [saved, setSaved] = createSignal<Verbosity>(1);
  render(() => (
    <GuiStyleMenuButton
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

const menu = () => screen.queryByTestId('gui-style-menu');
const item = (style: string) =>
  menu()!.querySelector<HTMLElement>(`[data-gui-style-item="${style}"]`)!;

describe('the GUI style control', () => {
  it("shows the style's initial and opens the four styles, the current one checked", () => {
    mount();
    const button = screen.getByTestId('activity-verbosity');
    expect(button.textContent).toBe('C');
    expect(button.getAttribute('aria-label')).toBe('GUI style: Compact');
    expect(button.getAttribute('aria-haspopup')).toBe('menu');
    expect(menu()).toBeNull();
    fireEvent.click(button);
    expect(button.getAttribute('aria-expanded')).toBe('true');
    const radios = screen.getAllByRole('menuitemradio');
    expect(radios.map(r => r.getAttribute('data-gui-style-item'))).toEqual([
      'executive',
      'compact',
      'detailed',
      'full',
    ]);
    expect(radios.map(r => r.getAttribute('aria-checked'))).toEqual([
      'false',
      'true',
      'false',
      'false',
    ]);
  });

  it('chooses a style (its level), then saves it as the default', () => {
    const state = mount();
    fireEvent.click(screen.getByTestId('activity-verbosity'));
    fireEvent.click(item('full'));
    expect(state.level()).toBe(3);
    expect(menu()).toBeNull();
    expect(screen.getByTestId('activity-verbosity').textContent).toBe('F');
    expect(state.onShowGui).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('activity-verbosity'));
    const save = [...menu()!.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(b =>
      /Save as default/.test(b.textContent ?? ''),
    )!;
    fireEvent.click(save);
    expect(state.onSave).toHaveBeenCalledOnce();
    expect(state.saved()).toBe(3);
  });

  it('from another view, choosing a style shows GUI', () => {
    const state = mount({ guiShown: false });
    fireEvent.click(screen.getByTestId('activity-verbosity'));
    fireEvent.click(item('executive'));
    expect(state.level()).toBe(0);
    expect(state.onShowGui).toHaveBeenCalledOnce();
  });
});

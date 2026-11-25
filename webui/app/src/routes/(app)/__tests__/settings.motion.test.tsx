/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's motion controls (specs/Design-System/WebUI/settings.md,
 * Design-System.md "Motion"): Motion (System / On / Off, `ui.motion`) and
 * Motion speed (Slow / Normal / Fast, `ui.motionSpeed`) in the General tab,
 * next to Theme. A choice applies at once to the root (`data-motion`,
 * `--motion-scale`) and is saved; the speed does nothing while motion is off.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';

import { setMotionSetting, setMotionSpeed } from '@agent-harbor/webui-shared/lib/motion';
import Settings from '../settings';

function renderSettings() {
  const history = createMemoryHistory();
  history.set({ value: '/settings' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="/settings" component={() => <Settings />} />
      </MemoryRouter>
    </MetaProvider>
  ));
}

const root = () => document.documentElement;
const checked = (name: string) =>
  within(screen.getByRole('radiogroup', { name }))
    .getAllByRole('radio')
    .filter(radio => radio.getAttribute('aria-checked') === 'true')
    .map(radio => radio.textContent);

describe('Settings motion controls', () => {
  afterEach(() => {
    setMotionSetting('system');
    setMotionSpeed('normal');
    localStorage.clear();
    cleanup();
  });

  it('shows Motion (System, On, Off) and Motion speed (Slow, Normal, Fast) with the defaults checked', () => {
    renderSettings();
    expect(
      within(screen.getByRole('radiogroup', { name: 'Motion' }))
        .getAllByRole('radio')
        .map(radio => radio.textContent),
    ).toEqual(['System', 'On', 'Off']);
    expect(checked('Motion')).toEqual(['System']);
    expect(checked('Motion speed')).toEqual(['Normal']);
  });

  it('a choice applies to the root at once and is saved; speed is ignored while motion is off', () => {
    renderSettings();
    fireEvent.click(screen.getByTestId('settings-motion-on'));
    expect(root().getAttribute('data-motion')).toBe('on');
    expect(localStorage.getItem('ah.ui.motion')).toBe('on');

    fireEvent.click(screen.getByTestId('settings-motion-speed-fast'));
    expect(root().style.getPropertyValue('--motion-scale')).toBe('0.6');
    expect(localStorage.getItem('ah.ui.motionSpeed')).toBe('fast');
    expect(checked('Motion speed')).toEqual(['Fast']);

    fireEvent.click(screen.getByTestId('settings-motion-off'));
    expect(root().getAttribute('data-motion')).toBe('off');
    const slow = screen.getByTestId('settings-motion-speed-slow');
    expect(slow.getAttribute('aria-disabled')).toBe('true');
    fireEvent.click(slow);
    expect(checked('Motion speed')).toEqual(['Fast']);
    expect(localStorage.getItem('ah.ui.motionSpeed')).toBe('fast');
  });
});

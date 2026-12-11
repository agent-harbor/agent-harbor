/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Calls (specs/WebUI-PRD.md WCALL-AREQ8), its row "Notify me of
 * calls when this tab is in the background" (WCALL-AREQ3): a Turn on button
 * that asks the browser, and what it says when it is on, blocked, or not
 * offered.
 *
 * Mocks, and why: the browser's Notification is a fake (an automated run
 * cannot answer a real permission prompt), passed through the component's
 * prop as the live page passes the browser's.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import { CallsSettings } from '../CallsSettings';

afterEach(cleanup);

function fake(permission: NotificationPermission, answer: NotificationPermission = 'granted') {
  const api = {
    permission,
    requestPermission: vi.fn(async () => {
      api.permission = answer;
      return answer;
    }),
  };
  return api;
}

describe('Settings → Calls (WCALL-AREQ8)', () => {
  it('wcall_areq3_turn_on_asks_the_browser_and_says_it_is_on', async () => {
    const api = fake('default');
    render(() => <CallsSettings notifications={api} />);
    expect(screen.getByText('Notify me of calls when this tab is in the background')).toBeTruthy();
    fireEvent.click(screen.getByTestId('calls-notify-turn-on'));
    await waitFor(() => expect(screen.getByTestId('calls-notify-on')).toBeTruthy());
    expect(api.requestPermission).toHaveBeenCalledTimes(1);
  });

  it('blocked: says how to allow it, and offers no button', () => {
    render(() => <CallsSettings notifications={fake('denied')} />);
    expect(screen.getByTestId('calls-notify-blocked').textContent).toContain('site settings');
    expect(screen.queryByTestId('calls-notify-turn-on')).toBeNull();
  });

  it("vcp_m1i_this_device's_name_is_shown_and_saved", async () => {
    let saved: string | undefined;
    const deviceName = {
      defaultName: 'Firefox on Linux',
      current: () => saved ?? 'Firefox on Linux',
      save: async (name: string) => {
        saved = name;
      },
    };
    render(() => <CallsSettings notifications={fake('default')} deviceName={deviceName} />);
    const field = screen.getByTestId('calls-device-name-input') as HTMLInputElement;
    expect(field.value).toBe('Firefox on Linux');
    fireEvent.input(field, { target: { value: 'Kitchen laptop' } });
    fireEvent.click(screen.getByTestId('calls-device-name-save'));
    await waitFor(() => expect(screen.getByTestId('calls-device-name-saved')).toBeTruthy());
    expect(saved).toBe('Kitchen laptop');
  });

  it('a browser without notifications says so', () => {
    render(() => <CallsSettings notifications={undefined} />);
    expect(screen.getByTestId('calls-notify-unsupported')).toBeTruthy();
  });

  it('turns large-screen mode on for this device (WCALL-AREQ8)', async () => {
    const set = vi.fn(async (_on: boolean) => undefined);
    const [enabled, setEnabled] = createSignal(false);
    render(() => (
      <CallsSettings
        notifications={fake('default')}
        largeScreen={{
          enabled,
          set: async on => {
            setEnabled(on);
            await set(on);
          },
        }}
      />
    ));
    const toggle = screen.getByTestId('calls-large-screen-toggle') as HTMLInputElement;
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() => expect(set).toHaveBeenCalledWith(true));
    expect(toggle.checked).toBe(true);
  });
});

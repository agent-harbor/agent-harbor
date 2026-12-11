/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Calls → "Notify me of calls when this tab is in the background"
 * (specs/WebUI-PRD.md WCALL-AREQ3: system notifications "are asked for only
 * from" that button, "by that button, as the browsers require").
 *
 * Mocks, and why: the browser's Notification is a fake whose permission and
 * requestPermission the test sets, because a real permission prompt cannot
 * be answered in an automated run; the unit is the states and when the
 * prompt is asked.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import { createNotifyPermission, type NotificationPermissionApi } from '../notify-permission';

function api(permission: NotificationPermission, answer: NotificationPermission = 'granted') {
  const fake = {
    permission,
    requestPermission: vi.fn(async () => {
      fake.permission = answer;
      return answer;
    }),
  };
  return fake;
}

const make = (notification: NotificationPermissionApi | undefined) =>
  createRoot(() => createNotifyPermission(notification));

describe('the calls notification permission (WCALL-AREQ3)', () => {
  it('reads the state without asking: off, on, blocked', () => {
    expect(make(api('default')).state()).toBe('off');
    expect(make(api('granted')).state()).toBe('on');
    expect(make(api('denied')).state()).toBe('blocked');
  });

  it('wcall_areq3_notifications_are_asked_only_by_the_button', async () => {
    const fake = api('default');
    const permission = make(fake);
    expect(fake.requestPermission).not.toHaveBeenCalled();
    await permission.turnOn();
    expect(fake.requestPermission).toHaveBeenCalledTimes(1);
    expect(permission.state()).toBe('on');
  });

  it('a refused prompt leaves it blocked', async () => {
    const permission = make(api('default', 'denied'));
    await permission.turnOn();
    expect(permission.state()).toBe('blocked');
  });

  it('does not ask again once granted or blocked: the browser would not show the prompt', async () => {
    for (const state of ['granted', 'denied'] as const) {
      const fake = api(state);
      await make(fake).turnOn();
      expect(fake.requestPermission).not.toHaveBeenCalled();
    }
  });

  it('a browser without notifications says so', async () => {
    const permission = make(undefined);
    expect(permission.state()).toBe('unsupported');
    await permission.turnOn();
    expect(permission.state()).toBe('unsupported');
  });

  it('a prompt that throws (an old callback-style browser) leaves the state as the browser reports it', async () => {
    const fake = {
      permission: 'default' as NotificationPermission,
      requestPermission: vi.fn(async (): Promise<NotificationPermission> => {
        throw new Error('no promise form');
      }),
    };
    const permission = make(fake);
    await permission.turnOn();
    expect(permission.state()).toBe('off');
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser's ring notifications (ring-alert-browser.ts, WebUI-PRD.md
 * WCALL-AREQ3): shown only once the permission is granted, and a click
 * focuses the tab and opens the ring (the shell turns that into
 * `/calls/{id}`, marked to answer). Mocks: a stand-in `Notification` global, because
 * jsdom has none and a real one needs the browser's permission prompt; the
 * unit is the notifier's use of that API.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import { STORY_URGENT_RING } from '../../../../stand-ins/calls';
import { createBrowserRingNotifier } from '../ring-alert-browser';

class FakeNotification {
  static permission: NotificationPermission = 'granted';
  static shown: FakeNotification[] = [];
  onclick: (() => void) | null = null;
  closed = false;
  constructor(
    readonly title: string,
    readonly options: NotificationOptions,
  ) {
    FakeNotification.shown.push(this);
  }
  close() {
    this.closed = true;
  }
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  FakeNotification.shown = [];
  FakeNotification.permission = 'granted';
});

describe('createBrowserRingNotifier (WCALL-AREQ3)', () => {
  it('opens the ring when its notification is clicked, after focusing this tab', () => {
    vi.stubGlobal('Notification', FakeNotification);
    const focus = vi.spyOn(window, 'focus').mockImplementation(() => undefined);
    const opened: string[] = [];
    createBrowserRingNotifier(ringId => opened.push(ringId))!.show(STORY_URGENT_RING);
    const [notification] = FakeNotification.shown;
    expect(notification?.options.tag).toBe(`ah-ring-${STORY_URGENT_RING.ringId}`);
    notification!.onclick!();
    expect(focus).toHaveBeenCalledOnce();
    expect(notification!.closed).toBe(true);
    expect(opened).toEqual([STORY_URGENT_RING.ringId]);
  });

  it('shows nothing until the permission is granted', () => {
    vi.stubGlobal('Notification', FakeNotification);
    FakeNotification.permission = 'default';
    createBrowserRingNotifier(() => undefined)!.show(STORY_URGENT_RING);
    expect(FakeNotification.shown).toEqual([]);
  });

  it('is absent in a browser without notifications', () => {
    vi.stubGlobal('Notification', undefined);
    expect(createBrowserRingNotifier(() => undefined)).toBeUndefined();
  });
});

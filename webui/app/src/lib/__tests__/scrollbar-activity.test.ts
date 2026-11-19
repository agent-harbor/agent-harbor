/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A quiet scrollbar stays shown while it is dragged (trackScrollbarActivity):
 * a scroll while a pointer is pressed, with no wheel or key behind it, marks
 * the scroller until the press ends and the scrolling settles; a wheel's or a
 * program's scroll does not.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  SCROLLBAR_ACTIVE_ATTR,
  trackScrollbarActivity,
} from '@agent-harbor/webui-shared/lib/scrollbar-activity';

describe('trackScrollbarActivity', () => {
  let root: HTMLDivElement;
  let scroller: HTMLDivElement;
  let stop: () => void;
  let clock = 1000;
  beforeEach(() => {
    vi.useFakeTimers();
    root = document.createElement('div');
    scroller = document.createElement('div');
    root.append(scroller);
    document.body.append(root);
    stop = trackScrollbarActivity(root, { idleMs: 800, now: () => clock });
  });
  afterEach(() => {
    stop();
    root.remove();
    vi.useRealTimers();
  });
  const scroll = () => scroller.dispatchEvent(new Event('scroll'));
  const active = () => scroller.hasAttribute(SCROLLBAR_ACTIVE_ATTR);

  it('marks a scroller dragged with the pointer down, and clears it after the release', () => {
    scroller.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    clock += 1000;
    scroll();
    expect(active()).toBe(true);
    // Still pressed: it stays shown however long the drag lasts.
    vi.advanceTimersByTime(5000);
    expect(active()).toBe(true);
    window.dispatchEvent(new MouseEvent('pointerup'));
    vi.advanceTimersByTime(799);
    expect(active()).toBe(true);
    vi.advanceTimersByTime(1);
    expect(active()).toBe(false);
  });

  it('ignores a scroll with no press (the wheel, the follow-the-bottom)', () => {
    scroll();
    expect(active()).toBe(false);
  });

  it('ignores a scroll a wheel caused while a button happens to be down', () => {
    scroller.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    scroller.dispatchEvent(new WheelEvent('wheel', { bubbles: true }));
    scroll();
    expect(active()).toBe(false);
  });

  it('clears the mark when it stops', () => {
    scroller.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    clock += 1000;
    scroll();
    stop();
    expect(active()).toBe(false);
    stop = () => undefined;
  });
});

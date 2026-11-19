/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createStickToBottom } from '@agent-harbor/webui-shared/lib/stick-to-bottom';

/** A scrolling element whose sizes the test sets (jsdom lays nothing out). */
function feed(scrollHeight = 1000, clientHeight = 200) {
  const el = document.createElement('div');
  let top = scrollHeight - clientHeight;
  let height = scrollHeight;
  Object.defineProperty(el, 'scrollHeight', { get: () => height });
  Object.defineProperty(el, 'clientHeight', { get: () => clientHeight });
  Object.defineProperty(el, 'clientWidth', { get: () => 300 });
  Object.defineProperty(el, 'scrollTop', {
    get: () => top,
    set: (value: number) => {
      top = Math.max(0, Math.min(value, height - clientHeight));
    },
  });
  el.scrollTo = ((opts: ScrollToOptions) => {
    el.scrollTop = opts.top ?? top;
    el.dispatchEvent(new Event('scroll'));
  }) as typeof el.scrollTo;
  el.getBoundingClientRect = () =>
    ({ left: 0, top: 0, width: 310, height: clientHeight }) as DOMRect;
  document.body.appendChild(el);
  return {
    el,
    grow: (by: number) => (height += by),
    userScrollTo: (value: number) => {
      el.scrollTop = value;
      el.dispatchEvent(new Event('scroll'));
    },
  };
}

function setup() {
  return createRoot(dispose => {
    const changes: boolean[] = [];
    const stick = createStickToBottom({ onChange: value => changes.push(value) });
    const f = feed();
    const detach = stick.attach(f.el);
    return { stick, ...f, changes, dispose: () => (detach(), dispose()) };
  });
}

describe('createStickToBottom', () => {
  it('follows new content while at the bottom; growth alone never turns it off', () => {
    const t = setup();
    expect(t.stick.following()).toBe(true);
    t.grow(300);
    // A layout-driven scroll event while the feed is not at the bottom yet.
    t.el.dispatchEvent(new Event('scroll'));
    expect(t.stick.following()).toBe(true);
    t.stick.contentChanged();
    expect(t.el.scrollTop).toBe(1100);
    expect(t.changes).toEqual([]);
    t.dispose();
  });

  it('stops following at once on a wheel up, and does not snap back as content streams', () => {
    const t = setup();
    t.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -40 }));
    t.userScrollTo(500);
    expect(t.stick.following()).toBe(false);
    for (let i = 0; i < 5; i++) {
      t.grow(100);
      t.stick.contentChanged();
    }
    expect(t.el.scrollTop).toBe(500);
    expect(t.changes).toEqual([false]);
    t.dispose();
  });

  it('stops on the keys and the touch drags that scroll up', () => {
    for (const key of ['ArrowUp', 'PageUp', 'Home']) {
      const t = setup();
      t.el.dispatchEvent(new KeyboardEvent('keydown', { key }));
      expect(t.stick.following(), key).toBe(false);
      t.dispose();
    }
    const shift = setup();
    shift.el.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', shiftKey: true }));
    expect(shift.stick.following()).toBe(false);
    shift.dispose();
    const down = setup();
    down.el.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown' }));
    down.el.dispatchEvent(new WheelEvent('wheel', { deltaY: 40 }));
    expect(down.stick.following()).toBe(true);
    down.dispose();

    const touch = setup();
    const at = (y: number) => ({ touches: [{ clientY: y }] }) as unknown as TouchEventInit;
    touch.el.dispatchEvent(Object.assign(new Event('touchstart'), at(100)));
    touch.el.dispatchEvent(Object.assign(new Event('touchmove'), at(160)));
    expect(touch.stick.following()).toBe(false);
    touch.dispose();
  });

  it('stops when the scrollbar is dragged up', () => {
    const t = setup();
    t.el.dispatchEvent(new PointerEvent('pointerdown', { clientX: 305 }));
    t.userScrollTo(600);
    expect(t.stick.following()).toBe(false);
    window.dispatchEvent(new PointerEvent('pointerup'));
    t.dispose();
  });

  it('follows again once scrolled back to the very bottom, or resumed', () => {
    const t = setup();
    t.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -40 }));
    t.userScrollTo(400);
    expect(t.stick.following()).toBe(false);
    // Near is not enough: within a few pixels is.
    t.userScrollTo(780);
    expect(t.stick.following()).toBe(false);
    t.userScrollTo(800);
    expect(t.stick.following()).toBe(true);
    t.el.dispatchEvent(new WheelEvent('wheel', { deltaY: -40 }));
    t.userScrollTo(100);
    t.stick.resume();
    expect(t.stick.following()).toBe(true);
    expect(t.el.scrollTop).toBe(800);
    expect(t.changes).toEqual([false, true, false, true]);
    t.dispose();
  });
});

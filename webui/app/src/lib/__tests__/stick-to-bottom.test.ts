/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createStickToBottom } from '@agent-harbor/webui-shared/lib/stick-to-bottom';

/**
 * A scrolling element whose sizes the test sets (jsdom lays nothing out). A
 * smooth `scrollTo` animates in steps that `tick` plays; setting `scrollTop`
 * (or an instant `scrollTo`) stops it, as browsers do.
 */
function feed(scrollHeight = 1000, clientHeight = 200) {
  const el = document.createElement('div');
  let top = scrollHeight - clientHeight;
  let height = scrollHeight;
  let animation: number[] = [];
  const setTop = (value: number) => {
    top = Math.max(0, Math.min(value, height - clientHeight));
  };
  Object.defineProperty(el, 'scrollHeight', { get: () => height });
  Object.defineProperty(el, 'clientHeight', { get: () => clientHeight });
  Object.defineProperty(el, 'clientWidth', { get: () => 300 });
  Object.defineProperty(el, 'scrollTop', {
    get: () => top,
    set: (value: number) => {
      animation = [];
      setTop(value);
    },
  });
  el.scrollTo = ((opts: ScrollToOptions) => {
    const target = Math.min(opts.top ?? top, height - clientHeight);
    if (opts.behavior === 'smooth') {
      const from = top;
      animation = [1, 2, 3, 4].map(step => from + ((target - from) * step) / 4);
      return;
    }
    el.scrollTop = target;
    el.dispatchEvent(new Event('scroll'));
  }) as typeof el.scrollTo;
  el.getBoundingClientRect = () =>
    ({ left: 0, top: 0, width: 310, height: clientHeight }) as DOMRect;
  document.body.appendChild(el);
  return {
    el,
    grow: (by: number) => (height += by),
    /** One frame of a smooth scroll under way. */
    tick: () => {
      const next = animation.shift();
      if (next === undefined) return;
      setTop(next);
      el.dispatchEvent(new Event('scroll'));
    },
    animating: () => animation.length > 0,
    /** The browser moves the element (after the user's input) and reports it. */
    scrollEventAt: (value: number) => {
      el.scrollTop = value;
      el.dispatchEvent(new Event('scroll'));
    },
    wheel: (deltaY: number) => el.dispatchEvent(new WheelEvent('wheel', { deltaY })),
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
    t.wheel(-40);
    t.scrollEventAt(500);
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
    down.wheel(40);
    expect(down.stick.following()).toBe(true);
    down.dispose();

    const touch = setup();
    const at = (y: number) => ({ touches: [{ clientY: y }] }) as unknown as TouchEventInit;
    touch.el.dispatchEvent(Object.assign(new Event('touchstart'), at(100)));
    touch.el.dispatchEvent(Object.assign(new Event('touchmove'), at(160)));
    expect(touch.stick.following()).toBe(false);
    touch.dispose();
  });

  it('a key typed into a field of the feed never changes the state', () => {
    const t = setup();
    const field = document.createElement('textarea');
    t.el.appendChild(field);
    for (const key of ['ArrowUp', 'PageUp', 'Home']) {
      field.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    }
    field.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', shiftKey: true, bubbles: true }));
    expect(t.stick.following()).toBe(true);
    expect(t.changes).toEqual([]);
    t.dispose();
  });

  it('counts the feed’s own navigation keys (k and j on the task page)', () => {
    const t = createRoot(dispose => {
      const stick = createStickToBottom({ keys: { up: ['k'], down: ['j'] } });
      const f = feed();
      const detach = stick.attach(f.el);
      return { stick, ...f, dispose: () => (detach(), dispose()) };
    });
    t.el.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true }));
    expect(t.stick.following()).toBe(false);
    t.el.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', bubbles: true }));
    expect(t.stick.following()).toBe(true);
    t.dispose();
  });

  it('with the focus on the page, the keys count by the scroll they cause', () => {
    const t = setup();
    // PageUp on the page: the browser scrolls the feed last clicked.
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageUp', bubbles: true }));
    expect(t.stick.following()).toBe(true);
    t.scrollEventAt(600);
    expect(t.stick.following()).toBe(false);
    t.grow(200);
    t.stick.contentChanged();
    expect(t.el.scrollTop).toBe(600);
    // End on the page, down to the very bottom: following again.
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', bubbles: true }));
    t.scrollEventAt(1000);
    expect(t.stick.following()).toBe(true);
    expect(t.changes).toEqual([false, true]);
    t.dispose();
  });

  it('stops when the scrollbar is dragged up, and follows when dragged back to the bottom', () => {
    const t = setup();
    t.el.dispatchEvent(new PointerEvent('pointerdown', { clientX: 305 }));
    t.scrollEventAt(600);
    expect(t.stick.following()).toBe(false);
    t.scrollEventAt(800);
    expect(t.stick.following()).toBe(true);
    window.dispatchEvent(new PointerEvent('pointerup'));
    t.dispose();
  });

  it('follows again once the user scrolls down to the very bottom, or resumes', () => {
    const t = setup();
    t.wheel(-40);
    t.scrollEventAt(400);
    expect(t.stick.following()).toBe(false);
    // Near is not enough: the very bottom is.
    t.wheel(40);
    t.scrollEventAt(780);
    expect(t.stick.following()).toBe(false);
    t.scrollEventAt(798);
    expect(t.stick.following()).toBe(false);
    t.scrollEventAt(800);
    expect(t.stick.following()).toBe(true);
    t.wheel(-40);
    t.scrollEventAt(100);
    t.stick.resume();
    expect(t.stick.following()).toBe(true);
    expect(t.el.scrollTop).toBe(800);
    expect(t.changes).toEqual([false, true, false, true]);
    t.dispose();
  });

  it('a scroll that the user did not cause never resumes following', () => {
    const t = createRoot(dispose => {
      let clock = 0;
      const stick = createStickToBottom({ now: () => clock });
      const f = feed();
      const detach = stick.attach(f.el);
      const advance = (ms: number) => (clock += ms);
      return { stick, ...f, advance, dispose: () => (detach(), dispose()) };
    });
    t.wheel(-40);
    t.scrollEventAt(400);
    // Much later (no input since), the content shrinks and the browser clamps
    // the position to the bottom.
    t.advance(5000);
    t.scrollEventAt(800);
    expect(t.stick.following()).toBe(false);
    t.dispose();
  });

  describe('the race with the user scrolling up (the operator, 2026-11-19)', () => {
    it('a scroll event within a few pixels of the bottom after a wheel up keeps following off', () => {
      const t = setup();
      t.wheel(-40);
      // The first frame of the smooth wheel scroll: bottom − 2 px.
      t.scrollEventAt(798);
      expect(t.stick.following()).toBe(false);
      t.scrollEventAt(790);
      expect(t.stick.following()).toBe(false);
      expect(t.changes).toEqual([false]);
      t.dispose();
    });

    it('a wheel up during the feed’s own smooth scroll stops that scroll where it is', () => {
      const t = setup();
      t.grow(400);
      t.stick.contentChanged('smooth');
      t.tick();
      const reached = t.el.scrollTop;
      expect(reached).toBeGreaterThan(800);
      t.wheel(-40);
      expect(t.stick.following()).toBe(false);
      expect(t.animating()).toBe(false);
      // Whatever frames were still queued, the feed does not land at the bottom.
      for (let i = 0; i < 4; i++) t.tick();
      expect(t.el.scrollTop).toBe(reached);
      expect(t.stick.following()).toBe(false);
      expect(t.changes).toEqual([false]);
      t.dispose();
    });

    it('the feed’s own scroll events never change the state', () => {
      const t = setup();
      t.grow(400);
      t.stick.contentChanged('smooth');
      for (let i = 0; i < 4; i++) t.tick();
      expect(t.el.scrollTop).toBe(1200);
      expect(t.changes).toEqual([]);
      t.dispose();
    });

    it('new content after a scroll up does not move the feed', () => {
      const t = setup();
      t.wheel(-40);
      t.scrollEventAt(798);
      t.grow(200);
      t.stick.contentChanged();
      t.stick.contentChanged('smooth');
      for (let i = 0; i < 4; i++) t.tick();
      expect(t.el.scrollTop).toBe(798);
      expect(t.stick.following()).toBe(false);
      t.dispose();
    });
  });

  // ds-composer-grow: the composer under the feed grows upwards, so the feed
  // gets shorter, and its bottom line stays at its bottom edge.
  describe('when the feed itself gets shorter or taller', () => {
    function resizable() {
      const observers: Array<() => void> = [];
      const saved = globalThis.ResizeObserver;
      globalThis.ResizeObserver = class {
        constructor(private readonly callback: () => void) {}
        observe() {
          observers.push(() => this.callback());
        }
        unobserve() {}
        disconnect() {}
      } as unknown as typeof ResizeObserver;
      const el = document.createElement('div');
      let viewport = 400;
      let top = 600;
      Object.defineProperty(el, 'scrollHeight', { get: () => 1000 });
      Object.defineProperty(el, 'clientHeight', { get: () => viewport });
      Object.defineProperty(el, 'scrollTop', {
        get: () => top,
        set: (value: number) => (top = Math.max(0, Math.min(value, 1000 - viewport))),
      });
      el.scrollTo = ((opts: ScrollToOptions) =>
        (el.scrollTop = opts.top ?? top)) as typeof el.scrollTo;
      document.body.appendChild(el);
      return {
        el,
        resize: (to: number) => {
          viewport = to;
          observers.forEach(notify => notify());
        },
        restore: () => {
          globalThis.ResizeObserver = saved;
          el.remove();
        },
      };
    }

    it('following, the newest line stays in view', () => {
      const f = resizable();
      createRoot(dispose => {
        const stick = createStickToBottom();
        const detach = stick.attach(f.el);
        f.resize(340);
        expect(f.el.scrollTop).toBe(1000 - 340);
        f.resize(400);
        expect(f.el.scrollTop).toBe(600);
        detach();
        dispose();
      });
      f.restore();
    });

    it('not following, the line at the bottom edge stays there', () => {
      const f = resizable();
      createRoot(dispose => {
        const stick = createStickToBottom();
        const detach = stick.attach(f.el);
        stick.pause();
        f.el.scrollTop = 300;
        f.resize(340);
        expect(f.el.scrollTop).toBe(360);
        f.resize(400);
        expect(f.el.scrollTop).toBe(300);
        expect(stick.following()).toBe(false);
        detach();
        dispose();
      });
      f.restore();
    });
  });
});

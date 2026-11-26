/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed's virtual list: a bounded window of rows around the viewport,
 * offsets from measured heights kept by key, and seeking by index.
 */

import { createRoot, createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createRowVirtualizer } from '@agent-harbor/webui-shared/hooks/createRowVirtualizer';

/** A laid-out scroll container of `height` px and its list at the top. */
function boxes(height: number) {
  let scrollTop = 0;
  const container = {
    get scrollTop() {
      return scrollTop;
    },
    set scrollTop(value: number) {
      scrollTop = value;
    },
    clientHeight: height,
    getBoundingClientRect: () => ({ top: 0, height }) as DOMRect,
  } as unknown as HTMLElement;
  const list = {
    getBoundingClientRect: () => ({ top: -scrollTop, height: 1 }) as DOMRect,
  } as unknown as HTMLElement;
  return { container, list };
}

function setup(count: number) {
  return createRoot(dispose => {
    const [keys, setKeys] = createSignal(Array.from({ length: count }, (_, i) => `row-${i}`));
    const { container, list } = boxes(600);
    const virtual = createRowVirtualizer({
      keys,
      container: () => container,
      list: () => list,
      enabled: () => true,
      estimate: 50,
      overscanPx: 200,
    });
    virtual.update();
    return { virtual, container, setKeys, dispose };
  });
}

describe('tdp_areq25 createRowVirtualizer', () => {
  it('renders a bounded window of a 5,000-row list', () => {
    const { virtual, dispose } = setup(5000);
    const { start, end } = virtual.range();
    expect(start).toBe(0);
    // 600 px of viewport and 200 px of overscan at 50 px a row.
    expect(end - start + 1).toBeLessThanOrEqual(18);
    expect(virtual.totalHeight()).toBe(5000 * 50);
    expect(virtual.bottomPad()).toBe(5000 * 50 - virtual.offsetOf(end + 1));
    dispose();
  });

  it("keeps a held row rendered (the pending fork's row, TDP-AREQ7): the window widens to reach it", () => {
    createRoot(dispose => {
      const [keep, setKeep] = createSignal<number | undefined>(undefined);
      const { container, list } = boxes(600);
      const virtual = createRowVirtualizer({
        keys: () => Array.from({ length: 5000 }, (_, i) => `row-${i}`),
        container: () => container,
        list: () => list,
        enabled: () => true,
        estimate: 50,
        overscanPx: 200,
        keep,
      });
      virtual.scrollToIndex(4000);
      const plain = virtual.range();
      expect(plain.start).toBeGreaterThan(3900);
      // Held above the viewport: the window starts there.
      setKeep(3500);
      expect(virtual.range()).toEqual({ start: 3500, end: plain.end });
      // Held below: it ends there.
      setKeep(4500);
      expect(virtual.range()).toEqual({ start: plain.start, end: 4500 });
      // Out of range or released: the plain window.
      setKeep(9999);
      expect(virtual.range()).toEqual(plain);
      setKeep(undefined);
      expect(virtual.range()).toEqual(plain);
      dispose();
    });
  });

  it('scrolls to a row by index and the window follows', () => {
    const { virtual, container, dispose } = setup(5000);
    virtual.scrollToIndex(4000);
    expect(container.scrollTop).toBe(4000 * 50);
    const { start, end } = virtual.range();
    expect(start).toBeLessThanOrEqual(4000);
    expect(end).toBeGreaterThan(4000);
    expect(virtual.topRow()).toEqual({ index: 4000, delta: 0 });
    dispose();
  });

  it('keeps measured heights by key when the rows change (an expansion)', () => {
    const { virtual, setKeys, dispose } = setup(10);
    const element = { getBoundingClientRect: () => ({ height: 200 }) } as unknown as HTMLElement;
    virtual.measure('row-3', element);
    return new Promise<void>(done =>
      setTimeout(() => {
        expect(virtual.offsetOf(4)).toBe(3 * 50 + 200);
        // Two members inserted after row 1: row-3 keeps its height.
        setKeys(['row-0', 'row-1', 'm-1', 'm-2', 'row-2', 'row-3', 'row-4']);
        expect(virtual.offsetOf(6)).toBe(5 * 50 + 200);
        dispose();
        done();
      }, 30),
    );
  });
});

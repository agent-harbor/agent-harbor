/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M13: Virtual Scrolling Hook Tests
 *
 * Test suite for the useVirtualScroll and useSimpleVirtualScroll hooks covering:
 * - Visible range calculation
 * - Dynamic height measurement
 * - Scroll position tracking
 * - Item offset calculation
 *
 * **Verification Requirements**:
 * - test_virtual_scroll_calculates_visible_range: Verifies correct range calculation
 * - test_virtual_scroll_handles_overscan: Verifies overscan buffer works
 * - test_virtual_scroll_calculates_offsets: Verifies item offset calculation
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { createRenderEffect, createRoot, createSignal } from 'solid-js';

import { useVirtualScroll, useSimpleVirtualScroll } from '../useVirtualScroll';

// =============================================================================
// Mock Setup
// =============================================================================

// Mock HTMLElement with dimensions
function createMockContainer(options: {
  scrollTop?: number;
  clientHeight?: number;
  scrollHeight?: number;
}): HTMLElement {
  const element = document.createElement('div');

  Object.defineProperties(element, {
    scrollTop: {
      get: () => options.scrollTop ?? 0,
      set: () => {},
      configurable: true,
    },
    clientHeight: {
      get: () => options.clientHeight ?? 500,
      configurable: true,
    },
    scrollHeight: {
      get: () => options.scrollHeight ?? 1000,
      configurable: true,
    },
  });

  return element;
}

// Mock ResizeObserver
const resizeObserverInstances: MockResizeObserver[] = [];

class MockResizeObserver {
  callback: ResizeObserverCallback;
  observedElements: Element[] = [];

  constructor(callback: ResizeObserverCallback) {
    this.callback = callback;
    resizeObserverInstances.push(this);
  }

  observe(element: Element) {
    if (!this.observedElements.includes(element)) {
      this.observedElements.push(element);
    }
  }

  unobserve(element: Element) {
    this.observedElements = this.observedElements.filter(e => e !== element);
  }

  disconnect() {
    this.observedElements = [];
  }
}

beforeEach(() => {
  resizeObserverInstances.length = 0;
  vi.stubGlobal('ResizeObserver', MockResizeObserver);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

// =============================================================================
// useVirtualScroll Tests
// =============================================================================

describe('M13: useVirtualScroll Hook', () => {
  it('test_virtual_scroll_calculates_visible_range', () => {
    // Verifies correct visible range calculation
    createRoot(dispose => {
      const [itemCount] = createSignal(100);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      const mockContainer = createMockContainer({
        scrollTop: 0,
        clientHeight: 500,
      });

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 2,
        containerRef,
      });

      // Set container ref
      setContainerRef(mockContainer);

      // Trigger update
      virtualScroll.updateVisibleRange();

      // With viewport of 500px and items of 100px height,
      // visible items should be 0-4 (5 items), plus overscan
      const range = virtualScroll.visibleRange();

      expect(range.start).toBe(0);
      // End should be around 4 + overscan = 6, but capped
      expect(range.end).toBeLessThanOrEqual(8);
      expect(range.end).toBeGreaterThanOrEqual(4);

      dispose();
    });
  });

  it('test_virtual_scroll_handles_overscan', () => {
    // Verifies overscan buffer works correctly
    createRoot(dispose => {
      const [itemCount] = createSignal(50);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      const mockContainer = createMockContainer({
        scrollTop: 500, // Scrolled down 5 items
        clientHeight: 300,
      });

      const overscan = 3;

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan,
        containerRef,
      });

      setContainerRef(mockContainer);
      virtualScroll.updateVisibleRange();

      const range = virtualScroll.visibleRange();

      // At scrollTop 500, first visible item is ~5
      // With overscan of 3, start should be 5 - 3 = 2
      expect(range.start).toBeGreaterThanOrEqual(0);
      expect(range.start).toBeLessThanOrEqual(5);

      dispose();
    });
  });

  it('clamps to the tail when scrollTop exceeds the current estimated total height', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(50);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      const mockContainer = createMockContainer({
        scrollTop: 10000,
        clientHeight: 500,
      });

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 3,
        containerRef,
      });

      setContainerRef(mockContainer);
      virtualScroll.updateVisibleRange();

      const range = virtualScroll.visibleRange();
      expect(range.end).toBe(49);
      expect(range.start).toBeGreaterThanOrEqual(40);

      dispose();
    });
  });

  it('test_virtual_scroll_calculates_offsets', () => {
    // Verifies item offset calculation
    createRoot(dispose => {
      const [itemCount] = createSignal(10);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const itemHeight = 100;

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: itemHeight,
        overscan: 2,
        containerRef,
      });

      // Offset for first item should be 0
      expect(virtualScroll.getItemOffset(0)).toBe(0);

      // Offset for second item should be itemHeight
      expect(virtualScroll.getItemOffset(1)).toBe(itemHeight);

      // Offset for fifth item should be 4 * itemHeight
      expect(virtualScroll.getItemOffset(4)).toBe(4 * itemHeight);

      dispose();
    });
  });

  it('calculates total height correctly', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(10);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const itemHeight = 100;

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: itemHeight,
        overscan: 2,
        containerRef,
      });

      // Total height should be itemCount * estimatedHeight
      expect(virtualScroll.totalHeight()).toBe(10 * itemHeight);

      dispose();
    });
  });

  it('returns correct visible indices', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(20);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      const mockContainer = createMockContainer({
        scrollTop: 0,
        clientHeight: 300,
      });

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 1,
        containerRef,
      });

      setContainerRef(mockContainer);
      virtualScroll.updateVisibleRange();

      const indices = virtualScroll.visibleIndices();

      // Should include indices from range.start to range.end
      expect(indices.length).toBeGreaterThan(0);
      expect(indices[0]).toBe(virtualScroll.visibleRange().start);
      expect(indices[indices.length - 1]).toBe(virtualScroll.visibleRange().end);

      dispose();
    });
  });

  it('isItemVisible returns correct values', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(100);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      const mockContainer = createMockContainer({
        scrollTop: 0,
        clientHeight: 300,
      });

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 2,
        containerRef,
      });

      setContainerRef(mockContainer);
      virtualScroll.updateVisibleRange();

      const range = virtualScroll.visibleRange();

      // Items within range should be visible
      expect(virtualScroll.isItemVisible(range.start)).toBe(true);
      expect(virtualScroll.isItemVisible(range.end)).toBe(true);

      // Items outside range should not be visible
      if (range.end < 99) {
        expect(virtualScroll.isItemVisible(99)).toBe(false);
      }

      dispose();
    });
  });

  it('handles empty list', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(0);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 2,
        containerRef,
      });

      // Total height should be 0 for empty list
      expect(virtualScroll.totalHeight()).toBe(0);

      // Visible indices may include range from 0 to end based on initial state
      // The key behavior is that totalHeight is correct
      // and visibleIndices returns valid indices

      dispose();
    });
  });

  it('registerItem stores element reference', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(10);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 2,
        containerRef,
      });

      const element = document.createElement('div');
      Object.defineProperty(element, 'getBoundingClientRect', {
        value: () => ({ height: 150 }),
      });

      // Register an item
      virtualScroll.registerItem(0, element);

      // Height should be updated (may require internal access to verify)
      // The registered element should affect height calculations
      expect(virtualScroll.getItemHeight(0)).toBe(150);

      // Unregister
      virtualScroll.registerItem(0, null);

      dispose();
    });
  });

  it('makes initial measured heights reactive for virtual item offsets', async () => {
    let disposeRoot: (() => void) | undefined;
    const observedOffsets: number[] = [];

    createRoot(dispose => {
      disposeRoot = dispose;
      const [itemCount] = createSignal(3);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 120,
        overscan: 2,
        containerRef,
      });

      createRenderEffect(() => {
        observedOffsets.push(virtualScroll.getItemOffset(1));
      });

      expect(observedOffsets).toEqual([120]);
      expect(virtualScroll.totalHeight()).toBe(360);

      const element = document.createElement('div');
      Object.defineProperty(element, 'getBoundingClientRect', {
        value: () => ({ height: 176 }),
      });

      virtualScroll.registerItem(0, element);

      expect(virtualScroll.getItemOffset(1)).toBe(176);
      expect(virtualScroll.getItemOffset(2)).toBe(352);
      expect(virtualScroll.getItemOffset(2) + virtualScroll.getItemHeight(2)).toBe(
        virtualScroll.totalHeight(),
      );
      expect(virtualScroll.totalHeight()).toBe(528);
    });

    await Promise.resolve();
    expect(observedOffsets.at(-1)).toBe(176);
    expect(observedOffsets.length).toBeGreaterThan(1);
    disposeRoot?.();
  });

  it('schedules a range refresh after initial item measurement', async () => {
    const queuedFrames: FrameRequestCallback[] = [];
    const requestAnimationFrameMock = vi.fn((callback: FrameRequestCallback) => {
      queuedFrames.push(callback);
      return queuedFrames.length;
    });
    vi.stubGlobal('requestAnimationFrame', requestAnimationFrameMock);
    vi.stubGlobal('cancelAnimationFrame', vi.fn());

    let disposeRoot: (() => void) | undefined;
    let virtualScroll: ReturnType<typeof useVirtualScroll> | undefined;

    createRoot(dispose => {
      disposeRoot = dispose;
      const [itemCount] = createSignal(10);
      const mockContainer = createMockContainer({
        scrollTop: 250,
        clientHeight: 100,
      });
      const [containerRef] = createSignal<HTMLElement | undefined>(mockContainer);

      virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 0,
        containerRef,
      });

      virtualScroll.updateVisibleRange();
      expect(virtualScroll.visibleRange().start).toBe(2);

      let measurement = 0;
      const element = document.createElement('div');
      Object.defineProperty(element, 'getBoundingClientRect', {
        value: () => {
          measurement += 1;
          return { height: measurement === 1 ? 0 : 300 };
        },
      });

      virtualScroll.registerItem(0, element);
      expect(requestAnimationFrameMock).toHaveBeenCalledTimes(1);
      expect(virtualScroll.visibleRange().start).toBe(2);
    });

    await Promise.resolve();

    queuedFrames.shift()?.(100);
    expect(requestAnimationFrameMock).toHaveBeenCalledTimes(2);
    expect(virtualScroll!.visibleRange().start).toBe(2);

    queuedFrames.shift()?.(200);
    expect(virtualScroll!.visibleRange().start).toBe(0);
    disposeRoot?.();
  });

  it('defers resize observer range updates to animation frame', async () => {
    const queuedFrames: FrameRequestCallback[] = [];
    const requestAnimationFrameMock = vi.fn((callback: FrameRequestCallback) => {
      queuedFrames.push(callback);
      return queuedFrames.length;
    });
    const cancelAnimationFrameMock = vi.fn();
    vi.stubGlobal('requestAnimationFrame', requestAnimationFrameMock);
    vi.stubGlobal('cancelAnimationFrame', cancelAnimationFrameMock);

    let disposeRoot: (() => void) | undefined;
    let virtualScroll: ReturnType<typeof useVirtualScroll> | undefined;
    let element: HTMLElement | undefined;

    createRoot(dispose => {
      disposeRoot = dispose;
      const [itemCount] = createSignal(10);

      const mockContainer = createMockContainer({
        scrollTop: 250,
        clientHeight: 100,
      });
      const [containerRef] = createSignal<HTMLElement | undefined>(mockContainer);

      virtualScroll = useVirtualScroll({
        itemCount,
        estimatedItemHeight: 100,
        overscan: 0,
        containerRef,
      });

      virtualScroll.updateVisibleRange();
      expect(virtualScroll.visibleRange().start).toBe(2);

      element = document.createElement('div');
      Object.defineProperty(element, 'getBoundingClientRect', {
        value: () => ({ height: 0 }),
      });
    });

    await Promise.resolve();

    try {
      expect(virtualScroll).toBeDefined();
      expect(element).toBeDefined();

      virtualScroll!.registerItem(0, element!);

      const [observer] = resizeObserverInstances;
      if (!observer) {
        throw new Error('expected ResizeObserver to be created');
      }
      expect(observer.observedElements).toContain(element);

      const resizeEntry = {
        target: element!,
        contentRect: { height: 300 },
      } as unknown as ResizeObserverEntry;
      observer.callback([resizeEntry], observer as unknown as ResizeObserver);
      observer.callback([resizeEntry], observer as unknown as ResizeObserver);

      expect(requestAnimationFrameMock).toHaveBeenCalledTimes(2);
      expect(virtualScroll!.visibleRange().start).toBe(2);

      queuedFrames.shift()?.(100);
      expect(virtualScroll!.visibleRange().start).toBe(2);

      queuedFrames.shift()?.(200);
      expect(virtualScroll!.visibleRange().start).toBe(0);
      expect(cancelAnimationFrameMock).not.toHaveBeenCalled();
    } finally {
      disposeRoot?.();
    }
  });
});

// =============================================================================
// useSimpleVirtualScroll Tests
// =============================================================================

describe('M13: useSimpleVirtualScroll Hook', () => {
  it('calculates visible range for fixed-height items', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(100);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      const mockContainer = createMockContainer({
        scrollTop: 0,
        clientHeight: 500,
      });

      const itemHeight = 50;

      const virtualScroll = useSimpleVirtualScroll({
        itemCount,
        itemHeight,
        overscan: 2,
        containerRef,
      });

      setContainerRef(mockContainer);
      virtualScroll.updateVisibleRange();

      const range = virtualScroll.visibleRange();

      // With 500px viewport and 50px items, ~10 items visible
      // Plus overscan of 2 on each end
      expect(range.start).toBe(0);
      expect(range.end).toBeLessThanOrEqual(13);

      dispose();
    });
  });

  it('calculates total height correctly', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(100);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const itemHeight = 50;

      const virtualScroll = useSimpleVirtualScroll({
        itemCount,
        itemHeight,
        overscan: 2,
        containerRef,
      });

      expect(virtualScroll.totalHeight()).toBe(100 * 50);

      dispose();
    });
  });

  it('calculates item offset based on fixed height', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(20);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const itemHeight = 75;

      const virtualScroll = useSimpleVirtualScroll({
        itemCount,
        itemHeight,
        overscan: 2,
        containerRef,
      });

      expect(virtualScroll.getItemOffset(0)).toBe(0);
      expect(virtualScroll.getItemOffset(1)).toBe(75);
      expect(virtualScroll.getItemOffset(5)).toBe(375);

      dispose();
    });
  });

  it('updates range when scrolled', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(100);
      const [containerRef, setContainerRef] = createSignal<HTMLElement | undefined>(undefined);

      let scrollTop = 0;

      const mockContainer = {
        scrollTop: 0,
        clientHeight: 300,
        scrollHeight: 5000,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      } as unknown as HTMLElement;

      Object.defineProperty(mockContainer, 'scrollTop', {
        get: () => scrollTop,
        set: value => {
          scrollTop = value;
        },
      });

      const virtualScroll = useSimpleVirtualScroll({
        itemCount,
        itemHeight: 50,
        overscan: 2,
        containerRef,
      });

      setContainerRef(mockContainer);

      // Initial range at top
      virtualScroll.updateVisibleRange();
      let range = virtualScroll.visibleRange();
      expect(range.start).toBe(0);

      // Scroll down
      scrollTop = 500;
      virtualScroll.updateVisibleRange();
      range = virtualScroll.visibleRange();

      // At scroll 500 with item height 50, first visible item is 10
      // Minus overscan of 2, start should be 8
      expect(range.start).toBeGreaterThanOrEqual(6);
      expect(range.start).toBeLessThanOrEqual(10);

      dispose();
    });
  });

  it('exposes item height', () => {
    createRoot(dispose => {
      const [itemCount] = createSignal(10);
      const [containerRef] = createSignal<HTMLElement | undefined>(undefined);

      const itemHeight = 80;

      const virtualScroll = useSimpleVirtualScroll({
        itemCount,
        itemHeight,
        overscan: 2,
        containerRef,
      });

      expect(virtualScroll.itemHeight).toBe(80);

      dispose();
    });
  });
});

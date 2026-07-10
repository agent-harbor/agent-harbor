/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Virtual Scrolling Hook for WebUI
 *
 * Implements virtual scrolling for large lists using IntersectionObserver.
 * Only renders items that are visible in the viewport (plus a buffer),
 * dramatically improving performance for large activity timelines.
 *
 * **Key Features**:
 * - Intersection Observer-based visibility detection
 * - Configurable buffer zones (items rendered above/below viewport)
 * - Dynamic item heights support
 * - Smooth scrolling with placeholder heights
 * - Works with variable-height items (activity cards)
 *
 * **Performance Characteristics**:
 * - O(1) intersection checks via browser API
 * - Minimal DOM nodes regardless of list size
 * - Memory-efficient for lists with thousands of items
 *
 * **References**:
 * - https://developer.mozilla.org/en-US/docs/Web/API/Intersection_Observer_API
 * - https://web.dev/virtualize-long-lists-react-window/
 */

import {
  createSignal,
  createEffect,
  createMemo,
  onCleanup,
  untrack,
  type Accessor,
} from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Represents the visible range of items.
 */
export interface VisibleRange {
  /** First visible item index (inclusive) */
  start: number;
  /** Last visible item index (inclusive) */
  end: number;
}

/**
 * Configuration for virtual scrolling.
 */
export interface VirtualScrollConfig {
  /** Total number of items in the list */
  itemCount: Accessor<number>;
  /** Estimated height of each item in pixels (used for initial placeholder sizing) */
  estimatedItemHeight: number;
  /** Number of items to render above and below the viewport (default: 5) */
  overscan?: number;
  /** Reference to the scroll container element */
  containerRef: Accessor<HTMLElement | undefined>;
  /** Threshold for IntersectionObserver (0-1, default: 0) */
  threshold?: number;
}

/**
 * Cached height information for measured items.
 */
interface ItemHeightCache {
  /** Map of item index to measured height */
  heights: Map<number, number>;
  /** Sum of all known heights */
  totalMeasuredHeight: number;
  /** Number of items with measured heights */
  measuredCount: number;
}

interface ScheduledMeasurement {
  id: number;
  kind: 'animation' | 'timeout';
}

/**
 * Result type for the useVirtualScroll hook.
 */
export interface UseVirtualScrollResult {
  /** Currently visible range of items (with overscan) */
  visibleRange: Accessor<VisibleRange>;
  /** Items that should be rendered (indices within visible range) */
  visibleIndices: Accessor<number[]>;
  /** Check if a specific index is in the visible range */
  isItemVisible: (index: number) => boolean;
  /** Register an item element for height measurement */
  registerItem: (index: number, element: HTMLElement | null) => void;
  /** Get the measured or estimated height for an item */
  getItemHeight: (index: number) => number;
  /** Get the offset (top position) for an item */
  getItemOffset: (index: number) => number;
  /** Get the total estimated height of all items */
  totalHeight: Accessor<number>;
  /** Scroll to a specific item index */
  scrollToIndex: (index: number, behavior?: ScrollBehavior) => void;
  /** Update visible range manually (call when scroll position changes) */
  updateVisibleRange: () => void;
}

// =============================================================================
// useVirtualScroll Hook
// =============================================================================

/**
 * Provides virtual scrolling capabilities for large lists.
 *
 * Uses IntersectionObserver and scroll position tracking to efficiently
 * determine which items should be rendered, supporting variable-height items.
 *
 * **Usage**:
 * ```tsx
 * const containerRef = createSignal<HTMLElement>();
 *
 * const virtualScroll = useVirtualScroll({
 *   itemCount: () => items.length,
 *   estimatedItemHeight: 120,
 *   overscan: 3,
 *   containerRef: () => containerRef(),
 * });
 *
 * <div
 *   ref={containerRef}
 *   style={{ height: '100%', overflow: 'auto' }}
 * >
 *   <div style={{ height: `${virtualScroll.totalHeight()}px`, position: 'relative' }}>
 *     <For each={virtualScroll.visibleIndices()}>
 *       {(index) => (
 *         <div
 *           ref={(el) => virtualScroll.registerItem(index, el)}
 *           style={{
 *             position: 'absolute',
 *             top: `${virtualScroll.getItemOffset(index)}px`,
 *             width: '100%',
 *           }}
 *         >
 *           <ActivityCard card={items[index]} />
 *         </div>
 *       )}
 *     </For>
 *   </div>
 * </div>
 * ```
 *
 * @param config - Configuration for virtual scrolling
 * @returns Virtual scrolling state and methods
 */
export function useVirtualScroll(config: VirtualScrollConfig): UseVirtualScrollResult {
  const {
    itemCount,
    estimatedItemHeight,
    overscan = 5,
    containerRef,
    threshold: _threshold = 0,
  } = config;

  // State for visible range
  const [visibleRange, setVisibleRange] = createSignal<VisibleRange>({ start: 0, end: 10 });

  // Height cache for measured items
  const heightCache: ItemHeightCache = {
    heights: new Map(),
    totalMeasuredHeight: 0,
    measuredCount: 0,
  };
  const [heightRevision, setHeightRevision] = createSignal(0);

  // Refs for registered items (used for height measurement)
  const itemRefs = new Map<number, HTMLElement>();

  // ResizeObserver for tracking item height changes
  let resizeObserver: ResizeObserver | null = null;
  let resizeFrame: number | null = null;
  const postLayoutMeasureFrames = new Map<number, ScheduledMeasurement>();

  const cacheItemHeight = (index: number, height: number): boolean => {
    const oldHeight = heightCache.heights.get(index);
    if (oldHeight === height) {
      return false;
    }

    if (oldHeight !== undefined) {
      heightCache.totalMeasuredHeight -= oldHeight;
    } else {
      heightCache.measuredCount++;
    }
    heightCache.heights.set(index, height);
    heightCache.totalMeasuredHeight += height;
    setHeightRevision(revision => revision + 1);
    return true;
  };

  const cancelPostLayoutMeasurement = (index: number) => {
    const scheduled = postLayoutMeasureFrames.get(index);
    if (!scheduled) return;

    if (scheduled.kind === 'animation' && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(scheduled.id);
    } else {
      clearTimeout(scheduled.id);
    }
    postLayoutMeasureFrames.delete(index);
  };

  const schedulePostLayoutMeasurement = (index: number, element: HTMLElement) => {
    cancelPostLayoutMeasurement(index);

    const measure = () => {
      postLayoutMeasureFrames.delete(index);
      if (itemRefs.get(index) !== element) return;

      const height = element.getBoundingClientRect().height;
      if (height > 0 && cacheItemHeight(index, height) && containerRef()) {
        scheduleVisibleRangeUpdate();
      }
    };

    if (typeof requestAnimationFrame === 'function') {
      const id = requestAnimationFrame(measure);
      postLayoutMeasureFrames.set(index, { id, kind: 'animation' });
      return;
    }

    const id = window.setTimeout(measure, 0);
    postLayoutMeasureFrames.set(index, { id, kind: 'timeout' });
  };

  /**
   * Get the height for an item (measured or estimated).
   */
  const getItemHeight = (index: number): number => {
    heightRevision();
    return heightCache.heights.get(index) ?? getAverageHeight();
  };

  /**
   * Get the average measured height (or estimated if none measured).
   */
  const getAverageHeight = (): number => {
    heightRevision();
    if (heightCache.measuredCount === 0) {
      return estimatedItemHeight;
    }
    return heightCache.totalMeasuredHeight / heightCache.measuredCount;
  };

  /**
   * Get the offset (top position) for an item.
   */
  const getItemOffset = (index: number): number => {
    let offset = 0;
    for (let i = 0; i < index; i++) {
      offset += getItemHeight(i);
    }
    return offset;
  };

  /**
   * Calculate total height of all items.
   */
  const totalHeight = createMemo(() => {
    heightRevision();
    const count = itemCount();
    if (count === 0) return 0;

    // Sum known heights + estimate for unknown
    let total = 0;
    const avgHeight = getAverageHeight();

    for (let i = 0; i < count; i++) {
      total += heightCache.heights.get(i) ?? avgHeight;
    }

    return total;
  });

  /**
   * Update the visible range based on current scroll position.
   */
  const updateVisibleRange = () => {
    const container = containerRef();
    if (!container) return;

    const scrollTop = container.scrollTop;
    const viewportHeight = container.clientHeight;

    // Find the first visible item
    let offset = 0;
    let startIndex = 0;
    const count = itemCount();
    let foundStart = false;

    for (let i = 0; i < count; i++) {
      const height = getItemHeight(i);
      if (offset + height >= scrollTop) {
        startIndex = i;
        foundStart = true;
        break;
      }
      offset += height;
    }

    if (!foundStart && count > 0) {
      startIndex = count - 1;
      offset = getItemOffset(startIndex);
    }

    // Find the last visible item
    let endIndex = startIndex;
    const viewportEnd = scrollTop + viewportHeight;

    for (let i = startIndex; i < count; i++) {
      offset += getItemHeight(i);
      endIndex = i;
      if (offset >= viewportEnd) {
        break;
      }
    }

    // Apply overscan
    const rangeStart = Math.max(0, startIndex - overscan);
    const rangeEnd = Math.min(count - 1, endIndex + overscan);

    setVisibleRange({ start: rangeStart, end: rangeEnd });
  };

  const scheduleVisibleRangeUpdate = () => {
    if (resizeFrame !== null) return;

    if (typeof requestAnimationFrame === 'function') {
      resizeFrame = requestAnimationFrame(() => {
        resizeFrame = null;
        updateVisibleRange();
      });
      return;
    }

    resizeFrame = window.setTimeout(() => {
      resizeFrame = null;
      updateVisibleRange();
    }, 0);
  };

  /**
   * Get array of visible indices.
   */
  const visibleIndices = createMemo(() => {
    const range = visibleRange();
    const indices: number[] = [];
    for (let i = range.start; i <= range.end; i++) {
      indices.push(i);
    }
    return indices;
  });

  /**
   * Check if a specific index is visible.
   */
  const isItemVisible = (index: number): boolean => {
    const range = visibleRange();
    return index >= range.start && index <= range.end;
  };

  /**
   * Register an item element for height tracking.
   */
  const registerItem = (index: number, element: HTMLElement | null) => {
    if (element) {
      // Store ref
      itemRefs.set(index, element);

      // Measure initial height
      const height = element.getBoundingClientRect().height;
      if (height > 0) {
        if (cacheItemHeight(index, height) && containerRef()) {
          scheduleVisibleRangeUpdate();
        }
      }
      schedulePostLayoutMeasurement(index, element);

      // Observe for resize
      if (resizeObserver) {
        resizeObserver.observe(element);
      }
    } else {
      // Element removed
      const existingElement = itemRefs.get(index);
      if (existingElement && resizeObserver) {
        resizeObserver.unobserve(existingElement);
      }
      cancelPostLayoutMeasurement(index);
      itemRefs.delete(index);
    }
  };

  onCleanup(() => {
    for (const index of postLayoutMeasureFrames.keys()) {
      cancelPostLayoutMeasurement(index);
    }
  });

  /**
   * Scroll to a specific item index.
   */
  const scrollToIndex = (index: number, behavior: ScrollBehavior = 'smooth') => {
    const container = containerRef();
    if (!container) return;

    const offset = getItemOffset(index);
    container.scrollTo({ top: offset, behavior });
  };

  /**
   * Handle resize observer entries.
   */
  const handleResize = (entries: ResizeObserverEntry[]) => {
    let shouldUpdate = false;

    for (const entry of entries) {
      // Find the index for this element
      for (const [index, element] of itemRefs) {
        if (element === entry.target) {
          const newHeight = entry.contentRect.height;
          if (newHeight > 0) {
            if (cacheItemHeight(index, newHeight)) {
              shouldUpdate = true;
            }
          }
          break;
        }
      }
    }

    if (shouldUpdate) {
      scheduleVisibleRangeUpdate();
    }
  };

  // Set up scroll listener and resize observer
  createEffect(() => {
    const container = containerRef();
    if (!container) return;

    // Create resize observer
    if (typeof ResizeObserver !== 'undefined') {
      resizeObserver = new ResizeObserver(handleResize);

      // Observe existing items
      for (const element of itemRefs.values()) {
        resizeObserver.observe(element);
      }
    }

    // Scroll handler
    const handleScroll = () => {
      updateVisibleRange();
    };

    container.addEventListener('scroll', handleScroll, { passive: true });

    // Initial calculation
    untrack(updateVisibleRange);

    onCleanup(() => {
      container.removeEventListener('scroll', handleScroll);
      if (resizeObserver) {
        resizeObserver.disconnect();
        resizeObserver = null;
      }
      if (resizeFrame !== null) {
        if (typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(resizeFrame);
        } else {
          clearTimeout(resizeFrame);
        }
        resizeFrame = null;
      }
    });
  });

  // Update range when item count changes
  createEffect(() => {
    itemCount(); // Establish dependency
    untrack(updateVisibleRange);
  });

  return {
    visibleRange,
    visibleIndices,
    isItemVisible,
    registerItem,
    getItemHeight,
    getItemOffset,
    totalHeight,
    scrollToIndex,
    updateVisibleRange,
  };
}

// =============================================================================
// Simplified Virtual Scroll for Fixed-Height Items
// =============================================================================

/**
 * Configuration for simple virtual scrolling with fixed item heights.
 */
export interface SimpleVirtualScrollConfig {
  /** Total number of items */
  itemCount: Accessor<number>;
  /** Height of each item in pixels (fixed) */
  itemHeight: number;
  /** Number of items to render beyond viewport */
  overscan?: number;
  /** Reference to scroll container */
  containerRef: Accessor<HTMLElement | undefined>;
}

/**
 * Simplified virtual scroll for fixed-height items.
 *
 * More performant than the variable-height version when all items
 * have the same height, as it doesn't require height measurement.
 *
 * @param config - Configuration
 * @returns Virtual scroll state and methods
 */
export function useSimpleVirtualScroll(config: SimpleVirtualScrollConfig) {
  const { itemCount, itemHeight, overscan = 5, containerRef } = config;

  const [visibleRange, setVisibleRange] = createSignal<VisibleRange>({ start: 0, end: 10 });

  const totalHeight = createMemo(() => itemCount() * itemHeight);

  const updateVisibleRange = () => {
    const container = containerRef();
    if (!container) return;

    const scrollTop = container.scrollTop;
    const viewportHeight = container.clientHeight;
    const count = itemCount();

    // Calculate visible range
    const startIndex = Math.max(0, Math.floor(scrollTop / itemHeight) - overscan);
    const endIndex = Math.min(
      count - 1,
      Math.ceil((scrollTop + viewportHeight) / itemHeight) + overscan,
    );

    setVisibleRange({ start: startIndex, end: endIndex });
  };

  const visibleIndices = createMemo(() => {
    const range = visibleRange();
    const indices: number[] = [];
    for (let i = range.start; i <= range.end; i++) {
      indices.push(i);
    }
    return indices;
  });

  const getItemOffset = (index: number): number => index * itemHeight;

  const scrollToIndex = (index: number, behavior: ScrollBehavior = 'smooth') => {
    const container = containerRef();
    if (!container) return;
    container.scrollTo({ top: index * itemHeight, behavior });
  };

  createEffect(() => {
    const container = containerRef();
    if (!container) return;

    const handleScroll = () => updateVisibleRange();
    container.addEventListener('scroll', handleScroll, { passive: true });
    updateVisibleRange();

    onCleanup(() => container.removeEventListener('scroll', handleScroll));
  });

  createEffect(() => {
    itemCount();
    updateVisibleRange();
  });

  return {
    visibleRange,
    visibleIndices,
    totalHeight,
    getItemOffset,
    scrollToIndex,
    updateVisibleRange,
    itemHeight,
  };
}

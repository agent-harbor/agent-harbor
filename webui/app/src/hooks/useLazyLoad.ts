/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Lazy Loading Hook for WebUI
 *
 * Provides intersection observer-based lazy loading for content that is
 * expensive to render, such as diff sections with syntax highlighting.
 *
 * **Key Features**:
 * - Deferred rendering until element is visible
 * - Configurable threshold and root margin
 * - Placeholder support during loading
 * - Optional trigger delay for debouncing
 *
 * **Performance Benefits**:
 * - Reduces initial render time for complex content
 * - Decreases memory usage for off-screen content
 * - Improves perceived performance via progressive loading
 *
 * **References**:
 * - https://developer.mozilla.org/en-US/docs/Web/API/Intersection_Observer_API
 * - https://web.dev/lazy-loading/
 */

import {
  createSignal,
  createEffect,
  onCleanup,
  type Accessor,
} from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Configuration for lazy loading.
 */
export interface LazyLoadConfig {
  /**
   * Threshold for triggering load (0-1).
   * 0 means load when any part is visible, 1 means load when fully visible.
   * Default: 0.1
   */
  threshold?: number;

  /**
   * Root margin for the intersection observer.
   * Positive values trigger loading before the element is visible.
   * Default: '100px 0px' (load 100px before entering viewport)
   */
  rootMargin?: string;

  /**
   * Delay in milliseconds before triggering load after intersection.
   * Useful for debouncing rapid scroll events.
   * Default: 0
   */
  triggerDelay?: number;

  /**
   * Whether to only load once (true) or reload on each intersection (false).
   * Default: true
   */
  loadOnce?: boolean;

  /**
   * Initial loading state (for SSR scenarios).
   * Default: false
   */
  initiallyLoaded?: boolean;
}

/**
 * Result type for the useLazyLoad hook.
 */
export interface UseLazyLoadResult {
  /** Whether the content should be loaded */
  shouldLoad: Accessor<boolean>;
  /** Whether the element is currently visible */
  isVisible: Accessor<boolean>;
  /** Ref callback to attach to the target element */
  setRef: (element: HTMLElement | null) => void;
  /** Manually trigger loading */
  forceLoad: () => void;
  /** Reset loading state (for reloading) */
  reset: () => void;
}

// =============================================================================
// useLazyLoad Hook
// =============================================================================

/**
 * Provides lazy loading functionality for expensive-to-render content.
 *
 * Uses IntersectionObserver to detect when an element enters the viewport
 * and triggers loading of its content.
 *
 * **Usage**:
 * ```tsx
 * function LazyDiff(props: { content: string }) {
 *   const { shouldLoad, setRef } = useLazyLoad({
 *     rootMargin: '200px 0px', // Start loading 200px before visible
 *     threshold: 0.1,
 *   });
 *
 *   return (
 *     <div ref={setRef} style={{ 'min-height': '200px' }}>
 *       <Show when={shouldLoad()} fallback={<DiffPlaceholder />}>
 *         <DiffViewer content={props.content} />
 *       </Show>
 *     </div>
 *   );
 * }
 * ```
 *
 * @param config - Configuration options
 * @returns Lazy load state and methods
 */
export function useLazyLoad(config: LazyLoadConfig = {}): UseLazyLoadResult {
  const {
    threshold = 0.1,
    rootMargin = '100px 0px',
    triggerDelay = 0,
    loadOnce = true,
    initiallyLoaded = false,
  } = config;

  const [shouldLoad, setShouldLoad] = createSignal(initiallyLoaded);
  const [isVisible, setIsVisible] = createSignal(false);
  const [targetElement, setTargetElement] = createSignal<HTMLElement | null>(null);

  let observer: IntersectionObserver | null = null;
  let delayTimeout: ReturnType<typeof setTimeout> | null = null;
  let hasLoadedOnce = initiallyLoaded;

  /**
   * Handle intersection observer callback.
   */
  const handleIntersection = (entries: IntersectionObserverEntry[]) => {
    for (const entry of entries) {
      setIsVisible(entry.isIntersecting);

      if (entry.isIntersecting) {
        // If already loaded and loadOnce is true, skip
        if (loadOnce && hasLoadedOnce) {
          continue;
        }

        // Apply delay if configured
        if (triggerDelay > 0) {
          if (delayTimeout) {
            clearTimeout(delayTimeout);
          }
          delayTimeout = setTimeout(() => {
            setShouldLoad(true);
            hasLoadedOnce = true;
          }, triggerDelay);
        } else {
          setShouldLoad(true);
          hasLoadedOnce = true;
        }
      } else if (!loadOnce) {
        // If not loadOnce, clear on exit
        if (delayTimeout) {
          clearTimeout(delayTimeout);
        }
        setShouldLoad(false);
      }
    }
  };

  /**
   * Set up the intersection observer.
   */
  createEffect(() => {
    const element = targetElement();

    // Clean up previous observer
    if (observer) {
      observer.disconnect();
      observer = null;
    }

    if (!element) return;

    // Check for IntersectionObserver support
    if (typeof IntersectionObserver === 'undefined') {
      // Fallback: just load immediately
      setShouldLoad(true);
      hasLoadedOnce = true;
      return;
    }

    // Create new observer
    observer = new IntersectionObserver(handleIntersection, {
      threshold,
      rootMargin,
    });

    observer.observe(element);
  });

  // Cleanup on unmount
  onCleanup(() => {
    if (observer) {
      observer.disconnect();
      observer = null;
    }
    if (delayTimeout) {
      clearTimeout(delayTimeout);
      delayTimeout = null;
    }
  });

  const setRef = (element: HTMLElement | null) => {
    setTargetElement(element);
  };

  const forceLoad = () => {
    setShouldLoad(true);
    hasLoadedOnce = true;
  };

  const reset = () => {
    hasLoadedOnce = false;
    setShouldLoad(false);
  };

  return {
    shouldLoad,
    isVisible,
    setRef,
    forceLoad,
    reset,
  };
}

// =============================================================================
// LazyLoadBatch Hook
// =============================================================================

/**
 * Configuration for batch lazy loading.
 */
export interface LazyLoadBatchConfig {
  /**
   * Number of items to load initially.
   * Default: 10
   */
  initialBatch?: number;

  /**
   * Number of items to load on each subsequent intersection.
   * Default: 10
   */
  batchSize?: number;

  /**
   * Threshold for the sentinel element.
   * Default: 0.5
   */
  threshold?: number;

  /**
   * Root margin for preloading.
   * Default: '200px 0px'
   */
  rootMargin?: string;
}

/**
 * Result type for batch lazy loading.
 */
export interface UseLazyLoadBatchResult {
  /** Number of items currently visible/loaded */
  visibleCount: Accessor<number>;
  /** Whether there are more items to load */
  hasMore: Accessor<boolean>;
  /** Ref callback for the sentinel element (place at end of list) */
  setSentinelRef: (element: HTMLElement | null) => void;
  /** Load more items manually */
  loadMore: () => void;
  /** Reset to initial state */
  reset: () => void;
}

/**
 * Provides batch lazy loading for large lists.
 *
 * Progressively loads items in batches as the user scrolls, using a
 * sentinel element at the end of the visible content.
 *
 * **Usage**:
 * ```tsx
 * function LazyFileList(props: { files: File[] }) {
 *   const { visibleCount, setSentinelRef, hasMore } = useLazyLoadBatch({
 *     initialBatch: 5,
 *     batchSize: 5,
 *   });
 *
 *   const visibleFiles = () => props.files.slice(0, visibleCount());
 *
 *   return (
 *     <div>
 *       <For each={visibleFiles()}>
 *         {(file) => <FileRow file={file} />}
 *       </For>
 *       <Show when={hasMore()}>
 *         <div ref={setSentinelRef} class="h-10">
 *           Loading more...
 *         </div>
 *       </Show>
 *     </div>
 *   );
 * }
 * ```
 *
 * @param totalItems - Accessor returning total number of items
 * @param config - Configuration options
 * @returns Batch lazy load state and methods
 */
export function useLazyLoadBatch(
  totalItems: Accessor<number>,
  config: LazyLoadBatchConfig = {},
): UseLazyLoadBatchResult {
  const {
    initialBatch = 10,
    batchSize = 10,
    threshold = 0.5,
    rootMargin = '200px 0px',
  } = config;

  const [visibleCount, setVisibleCount] = createSignal(initialBatch);
  const [sentinelElement, setSentinelElement] = createSignal<HTMLElement | null>(null);

  let observer: IntersectionObserver | null = null;

  const hasMore = () => visibleCount() < totalItems();

  const loadMore = () => {
    const current = visibleCount();
    const total = totalItems();
    const newCount = Math.min(current + batchSize, total);
    setVisibleCount(newCount);
  };

  const handleIntersection = (entries: IntersectionObserverEntry[]) => {
    for (const entry of entries) {
      if (entry.isIntersecting && hasMore()) {
        loadMore();
      }
    }
  };

  createEffect(() => {
    const element = sentinelElement();

    if (observer) {
      observer.disconnect();
      observer = null;
    }

    if (!element || !hasMore()) return;

    if (typeof IntersectionObserver === 'undefined') {
      // Fallback: load all
      setVisibleCount(totalItems());
      return;
    }

    observer = new IntersectionObserver(handleIntersection, {
      threshold,
      rootMargin,
    });

    observer.observe(element);
  });

  // Update visible count when total changes (e.g., items removed)
  createEffect(() => {
    const total = totalItems();
    const current = visibleCount();
    if (current > total) {
      setVisibleCount(total);
    }
  });

  onCleanup(() => {
    if (observer) {
      observer.disconnect();
      observer = null;
    }
  });

  const setSentinelRef = (element: HTMLElement | null) => {
    setSentinelElement(element);
  };

  const reset = () => {
    setVisibleCount(initialBatch);
  };

  return {
    visibleCount,
    hasMore,
    setSentinelRef,
    loadMore,
    reset,
  };
}

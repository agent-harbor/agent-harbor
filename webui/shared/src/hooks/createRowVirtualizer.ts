/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity feed's virtual list (AFP / TDP-AREQ25): only the rows near the
 * viewport are in the DOM. Rows have variable heights, measured as they render
 * and kept by the row's key, so expanding a group or changing the verbosity
 * (which changes the indices) keeps what was measured. The rows above and
 * below the rendered window are two spacers in the flow, so the content
 * around the list (a leading card, the fork marker) stays in place and the
 * follow-the-bottom scrolls work unchanged.
 *
 * Offsets are prefix sums over the heights (recomputed once per measurement
 * batch); the window is found by binary search: a 5,000-row session scrolls
 * and seeks without walking the list.
 */

import { createMemo, createSignal, onCleanup, type Accessor } from 'solid-js';

export interface RowVirtualizerOptions {
  /** The rows' stable keys, in order. */
  keys: Accessor<readonly string[]>;
  /** The scroll container. */
  container: Accessor<HTMLElement | undefined>;
  /** The list element (its top is where row 0 starts inside the container). */
  list: Accessor<HTMLElement | undefined>;
  /** Whether to virtualize; when false every row renders. */
  enabled: Accessor<boolean>;
  /** A row's height before it is measured. Default 72. */
  estimate?: number;
  /** Pixels rendered beyond each edge of the viewport. Default 300. */
  overscanPx?: number;
  /**
   * A row that stays rendered wherever the viewport is (the window widens to
   * reach it): the pending fork's row, whose sticky composer must not leave
   * the DOM when its place scrolls far away (TDP-AREQ7).
   */
  keep?: Accessor<number | undefined>;
}

export interface RowVirtualizer {
  /** The rows to render: indices `start` to `end` inclusive (empty when end < start). */
  range: Accessor<{ start: number; end: number }>;
  /** The spacer above the rendered rows, in pixels. */
  topPad: Accessor<number>;
  /** The spacer below them. */
  bottomPad: Accessor<number>;
  /** The whole list's height (measured and estimated). */
  totalHeight: Accessor<number>;
  /** A rendered row's element: measured now and whenever it resizes. */
  measure: (key: string, element: HTMLElement) => void;
  /** The top of row `index` within the list. */
  offsetOf: (index: number) => number;
  /** The row at a list offset. */
  indexAtOffset: (offset: number) => number;
  /** The row at the top of the viewport and how far its top is above it. */
  topRow: () => { index: number; delta: number } | undefined;
  /** Scrolls row `index` to the viewport's top (offset by `delta`) or centre. */
  scrollToIndex: (
    index: number,
    options?: { align?: 'start' | 'center'; delta?: number; behavior?: ScrollBehavior },
  ) => void;
  /** Recomputes the window (the container scrolled or resized). */
  update: () => void;
}

export function createRowVirtualizer(options: RowVirtualizerOptions): RowVirtualizer {
  const estimate = options.estimate ?? 72;
  const overscan = options.overscanPx ?? 300;
  const heights = new Map<string, number>();
  const [revision, setRevision] = createSignal(0);
  const [viewport, setViewport] = createSignal({ top: 0, height: 0 });
  let pendingFrame: number | null = null;

  // offsets[i] is the top of row i; offsets[n] the total.
  const offsets = createMemo(() => {
    revision();
    const keys = options.keys();
    const out = new Float64Array(keys.length + 1);
    for (let i = 0; i < keys.length; i++)
      out[i + 1] = out[i]! + (heights.get(keys[i]!) ?? estimate);
    return out;
  });

  const offsetOf = (index: number) => {
    const table = offsets();
    return table[Math.max(0, Math.min(index, table.length - 1))] ?? 0;
  };

  const indexAtOffset = (offset: number) => {
    const table = offsets();
    const n = table.length - 1;
    if (n <= 0) return 0;
    let lo = 0;
    let hi = n - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (table[mid]! <= offset) lo = mid;
      else hi = mid - 1;
    }
    return lo;
  };

  /** The list's top inside the container's scrolled content. */
  const listTop = () => {
    const container = options.container();
    const list = options.list();
    if (!container || !list) return 0;
    const listBox = list.getBoundingClientRect();
    const containerBox = container.getBoundingClientRect();
    // Not laid out (a hidden view, a test DOM): no offset to measure.
    if (listBox.height === 0 && containerBox.height === 0) return 0;
    return listBox.top - containerBox.top + container.scrollTop;
  };

  const update = () => {
    const container = options.container();
    if (!container) return;
    setViewport({ top: container.scrollTop - listTop(), height: container.clientHeight });
  };

  const range = createMemo(() => {
    const count = options.keys().length;
    if (!options.enabled()) return { start: 0, end: count - 1 };
    if (count === 0) return { start: 0, end: -1 };
    const { top, height } = viewport();
    // Before the container is laid out, a screenful from the top.
    const span = height > 0 ? height : 1000;
    const start = indexAtOffset(Math.max(0, top - overscan));
    const end = Math.min(count - 1, indexAtOffset(Math.max(0, top + span + overscan)));
    const keep = options.keep?.();
    if (keep === undefined || keep < 0 || keep >= count) return { start, end };
    return { start: Math.min(start, keep), end: Math.max(end, keep) };
  });

  const totalHeight = createMemo(() => {
    const table = offsets();
    return table[table.length - 1] ?? 0;
  });
  const topPad = createMemo(() => (options.enabled() ? offsetOf(range().start) : 0));
  const bottomPad = createMemo(() =>
    options.enabled() ? Math.max(0, totalHeight() - offsetOf(range().end + 1)) : 0,
  );

  const schedule = () => {
    if (pendingFrame !== null) return;
    const run = () => {
      pendingFrame = null;
      setRevision(value => value + 1);
      update();
    };
    pendingFrame =
      typeof requestAnimationFrame === 'function'
        ? requestAnimationFrame(run)
        : (setTimeout(run, 0) as unknown as number);
  };

  const elements = new Map<Element, string>();
  const record = (key: string, height: number) => {
    if (height <= 0) return;
    if (Math.abs((heights.get(key) ?? -1) - height) < 0.5) return;
    heights.set(key, height);
    schedule();
  };
  const observer =
    typeof ResizeObserver !== 'undefined'
      ? new ResizeObserver(entries => {
          for (const entry of entries) {
            const key = elements.get(entry.target);
            if (key === undefined) continue;
            if (!entry.target.isConnected) {
              observer?.unobserve(entry.target);
              elements.delete(entry.target);
              continue;
            }
            const box = entry.borderBoxSize?.[0];
            record(
              key,
              box ? box.blockSize : (entry.target as HTMLElement).getBoundingClientRect().height,
            );
          }
        })
      : null;

  // Measured by the observer, which reports a row's size once it is laid out
  // (reading it here, as each row is inserted, would lay the page out once
  // per row); without one (a test DOM), at once.
  const measure = (key: string, element: HTMLElement) => {
    elements.set(element, key);
    if (observer) observer.observe(element);
    else record(key, element.getBoundingClientRect().height);
  };

  const topRow = () => {
    const container = options.container();
    if (!container || options.keys().length === 0) return undefined;
    const top = container.scrollTop - listTop();
    const index = indexAtOffset(Math.max(0, top));
    return { index, delta: top - offsetOf(index) };
  };

  const scrollToIndex: RowVirtualizer['scrollToIndex'] = (index, opts = {}) => {
    const container = options.container();
    if (!container) return;
    const rowTop = listTop() + offsetOf(index);
    const top =
      opts.align === 'center'
        ? rowTop - container.clientHeight / 2 + (offsetOf(index + 1) - offsetOf(index)) / 2
        : rowTop + (opts.delta ?? 0);
    const target = Math.max(0, top);
    const behavior = opts.behavior ?? 'auto';
    if (behavior === 'auto' || typeof container.scrollTo !== 'function') {
      container.scrollTop = target;
    } else {
      container.scrollTo({ top: target, behavior });
    }
    // The window moves to the target at once (a smooth scroll, or a container
    // not laid out yet, reports its position later); the scroll events that
    // follow update it from the real position.
    setViewport({ top: target - listTop(), height: container.clientHeight });
  };

  onCleanup(() => {
    observer?.disconnect();
    if (pendingFrame !== null && typeof cancelAnimationFrame === 'function')
      cancelAnimationFrame(pendingFrame);
  });

  return {
    range,
    topPad,
    bottomPad,
    totalHeight,
    measure,
    offsetOf,
    indexAtOffset,
    topRow,
    scrollToIndex,
    update,
  };
}

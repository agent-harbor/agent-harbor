// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Readiness marks (specs/WebUI-Testing-Architecture.md, WTA-AREQ12).
 *
 * A ViewModel records when each element of its page first shows real data:
 * `markFirst(name)` when the element's first content appears (a stream's
 * first chunk, the first rows of a backfilled list) and `markReady(name)`
 * when the element is complete. Each is a browser `performance` mark
 * (`ready:<name>:first`, `ready:<name>`) recorded once per page load, so a
 * measurement harness (webui/app/scripts/measure-story-readiness.ts) or the
 * browser's performance panel can read the time from navigation start.
 *
 * Production-safe: outside a browser (server rendering, Node) every call is
 * a no-op, and inside one a mark costs one `performance.mark`.
 */

/** Prefix of every readiness mark name. */
export const READY_MARK_PREFIX = 'ready:';
/** Suffix of a first-content mark. */
export const FIRST_MARK_SUFFIX = ':first';

export type ReadinessPhase = 'first' | 'complete';

export interface ReadinessEntry {
  /** The mark name without the `ready:` prefix, e.g. `changes:first`. */
  name: string;
  /** The element, as passed to `markFirst` / `markReady`. */
  element: string;
  phase: ReadinessPhase;
  /** Milliseconds from navigation start. */
  ms: number;
}

function browserPerformance(): Performance | undefined {
  if (typeof window === 'undefined' || typeof performance === 'undefined') return undefined;
  if (typeof performance.mark !== 'function') return undefined;
  if (typeof performance.getEntriesByName !== 'function') return undefined;
  return performance;
}

function markOnce(markName: string): void {
  const perf = browserPerformance();
  if (!perf) return;
  try {
    // The performance timeline is the record of what was marked, so the
    // dedupe holds across module copies (a bundled and a source build).
    if (perf.getEntriesByName(markName, 'mark').length > 0) return;
    perf.mark(markName);
  } catch {
    // Instrumentation must never break the page.
  }
}

/** Record that `name` shows its first real content. Only the first call per page load counts. */
export function markFirst(name: string): void {
  markOnce(`${READY_MARK_PREFIX}${name}${FIRST_MARK_SUFFIX}`);
}

/**
 * Record that `name` is fully populated. Completion implies first content,
 * so a missing `markFirst` is recorded at the same moment. Only the first
 * call per page load counts.
 */
export function markReady(name: string): void {
  markFirst(name);
  markOnce(`${READY_MARK_PREFIX}${name}`);
}

/** Parse a mark name; `undefined` when it is not a readiness mark. */
export function parseReadinessMark(
  markName: string,
): Pick<ReadinessEntry, 'name' | 'element' | 'phase'> | undefined {
  if (!markName.startsWith(READY_MARK_PREFIX)) return undefined;
  const name = markName.slice(READY_MARK_PREFIX.length);
  if (name.endsWith(FIRST_MARK_SUFFIX)) {
    return { name, element: name.slice(0, -FIRST_MARK_SUFFIX.length), phase: 'first' };
  }
  return { name, element: name, phase: 'complete' };
}

/** The readiness marks recorded on this page load, in time order. Empty outside a browser. */
export function readinessReport(): ReadinessEntry[] {
  const perf = browserPerformance();
  if (!perf || typeof perf.getEntriesByType !== 'function') return [];
  const entries: ReadinessEntry[] = [];
  for (const mark of perf.getEntriesByType('mark')) {
    const parsed = parseReadinessMark(mark.name);
    if (parsed) entries.push({ ...parsed, ms: mark.startTime });
  }
  return entries.sort((a, b) => a.ms - b.ms);
}

/** Clear the readiness marks, so they can be recorded again. For tests. */
export function resetReadiness(): void {
  const perf = browserPerformance();
  if (!perf || typeof perf.clearMarks !== 'function') return;
  for (const mark of perf.getEntriesByType('mark')) {
    if (mark.name.startsWith(READY_MARK_PREFIX)) perf.clearMarks(mark.name);
  }
}

// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Click-to-open-file source-map hit-testing (TypeScript implementation).
 *
 * This is the WebUI/xterm.js side of the shared hit-test contract defined in
 * `specs/Public/Click-To-Open-File.md`. Given a source map (a list of link
 * spans produced eagerly by the executor and delivered as `SessionEvent`s) and
 * a cursor position, it answers "is there a link here and what are its
 * targets?".
 *
 * The Rust implementation lives in `ah-rest-api-contract`'s `link_map` module;
 * a cross-language conformance suite runs identical fixtures through both so the
 * two cannot drift. This module is intentionally pure and dependency-free so it
 * runs both under vitest and directly under Node's TypeScript type-stripping.
 */

/** {@link LinkSpan.kind} for an activity-text char range. */
export const SPAN_ACTIVITY = 0;
/** {@link LinkSpan.kind} for a terminal-grid range. */
export const SPAN_TERMINAL = 1;

/** One resolved target of a link span. */
export interface LinkTarget {
  /** Workspace-relative path. */
  path: string;
  /** Optional 1-based line location parsed off a `:line[:col]` suffix. */
  line?: number | null;
  /** Optional 1-based column location. */
  col?: number | null;
  /** Whether the target existed at the viewed snapshot. */
  exists?: boolean;
  /** Whether the target is a directory. */
  isDir?: boolean;
  /** Whether the file was modified during the session. */
  modifiedInSession?: boolean;
}

/** One `(span, targets)` entry of the source map. */
export interface LinkSpan {
  /** {@link SPAN_ACTIVITY} or {@link SPAN_TERMINAL}. */
  kind: number;
  /** Inclusive start (char offset for activity, column for terminal). */
  start: number;
  /** Exclusive end. */
  end: number;
  /** Absolute vt100 line index for terminal spans; `null` for activity. */
  line: number | null;
  /** PTY byte offset of the anchored line's first byte (terminal only). */
  anchorByte?: number;
  /** One or more resolved targets (already ranked). */
  targets: LinkTarget[];
}

/** Resolution outcome for a span given its target count. */
export type LinkResolution = 'none' | 'unique' | 'ambiguous';

/** Classify a target count into a resolution outcome. */
export function resolutionOf(count: number): LinkResolution {
  if (count === 0) return 'none';
  if (count === 1) return 'unique';
  return 'ambiguous';
}

/** The resolution outcome for a span. */
export function spanResolution(span: LinkSpan): LinkResolution {
  return resolutionOf(span.targets.length);
}

/**
 * Map a screen row + scroll offset to an absolute vt100 line index, so a span
 * found under the cursor is stable across scrolling.
 */
export function absLine(scrollTop: number, screenRow: number): number {
  return scrollTop + screenRow;
}

/**
 * Hit-test an activity-text cursor position (a char offset). Returns the first
 * span whose `[start, end)` range contains `charPos`, else `null`.
 */
export function hitTestActivity(spans: LinkSpan[], charPos: number): LinkSpan | null {
  for (const span of spans) {
    if (span.kind === SPAN_ACTIVITY && charPos >= span.start && charPos < span.end) {
      return span;
    }
  }
  return null;
}

/**
 * Hit-test a terminal-grid cursor position (absolute `line` + column `col`).
 * Returns the first span on that line whose column range `[start, end)`
 * contains `col`, else `null`.
 */
export function hitTestTerminal(spans: LinkSpan[], line: number, col: number): LinkSpan | null {
  for (const span of spans) {
    if (span.kind === SPAN_TERMINAL && span.line === line && col >= span.start && col < span.end) {
      return span;
    }
  }
  return null;
}

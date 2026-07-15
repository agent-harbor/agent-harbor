// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Click-to-open-file linkification for WebUI activity text.
 *
 * The executor's eager path resolver ships a **source map** — a batch of link
 * spans delivered as `SessionEvent::LinkSpans` (see
 * `specs/Public/Click-To-Open-File.md`). This module turns an activity event's
 * text plus its activity spans into a list of render segments: plain-text runs
 * interleaved with linked runs, each carrying the resolved target(s). The WebUI
 * renders those segments as links — it never scans the text for paths itself.
 *
 * The wire span shape (from Rust `serde`, snake_case `is_dir` /
 * `modified_in_session` / `anchor_byte`) is normalized here into the camelCase
 * {@link LinkSpan} shape used by the shared TS hit-test (`hit-test.ts`), so the
 * rest of the WebUI has one span representation.
 */

import { SPAN_ACTIVITY, type LinkSpan, type LinkTarget } from './hit-test.js';

/** Wire shape of a link target as serialized by the Rust contract. */
export interface LinkTargetWire {
  path: string;
  exists?: boolean;
  is_dir?: boolean;
  modified_in_session?: boolean;
  line?: number | null;
  col?: number | null;
}

/** Wire shape of a link span as serialized by the Rust contract. */
export interface LinkSpanWire {
  kind: number;
  start: number;
  end: number;
  line?: number | null;
  anchor_byte?: number;
  targets: LinkTargetWire[];
}

/** Normalize a single wire target into the camelCase {@link LinkTarget}. */
export function normalizeLinkTarget(wire: LinkTargetWire): LinkTarget {
  const target: LinkTarget = { path: wire.path };
  if (wire.line !== undefined && wire.line !== null) target.line = wire.line;
  if (wire.col !== undefined && wire.col !== null) target.col = wire.col;
  if (wire.exists !== undefined) target.exists = wire.exists;
  if (wire.is_dir !== undefined) target.isDir = wire.is_dir;
  if (wire.modified_in_session !== undefined) target.modifiedInSession = wire.modified_in_session;
  return target;
}

/** Normalize wire spans (snake_case) into the camelCase {@link LinkSpan}. */
export function normalizeLinkSpans(wire: LinkSpanWire[] | undefined | null): LinkSpan[] {
  if (!wire) return [];
  return wire.map(span => {
    const normalized: LinkSpan = {
      kind: span.kind,
      start: span.start,
      end: span.end,
      line: span.line ?? null,
      targets: span.targets.map(normalizeLinkTarget),
    };
    if (span.anchor_byte !== undefined) normalized.anchorByte = span.anchor_byte;
    return normalized;
  });
}

/**
 * One run of an activity text: plain text, or a link with its target(s).
 *
 * A `span` is present only for linked runs; a linked run always has at least one
 * target (zero-target spans are never emitted, per the resolver contract).
 */
export interface LinkSegment {
  /** The substring of the original text this run covers. */
  text: string;
  /** The link span for a linked run; absent for plain text. */
  span?: LinkSpan;
}

/**
 * Split an activity event's `text` into render segments using its activity link
 * spans. Only {@link SPAN_ACTIVITY} spans with at least one target and a valid,
 * non-empty `[start, end)` range inside the text become links; everything else
 * renders as plain text. Overlapping spans are resolved left-to-right (the
 * earliest-starting span wins; later overlaps are dropped).
 */
export function linkifyActivityText(text: string, spans: LinkSpan[]): LinkSegment[] {
  const links = spans
    .filter(
      span =>
        span.kind === SPAN_ACTIVITY &&
        span.targets.length > 0 &&
        span.start >= 0 &&
        span.end <= text.length &&
        span.start < span.end,
    )
    .slice()
    .sort((a, b) => a.start - b.start);

  const segments: LinkSegment[] = [];
  let cursor = 0;
  for (const span of links) {
    // Skip spans that overlap a previously emitted link run.
    if (span.start < cursor) continue;
    if (span.start > cursor) {
      segments.push({ text: text.slice(cursor, span.start) });
    }
    segments.push({ text: text.slice(span.start, span.end), span });
    cursor = span.end;
  }
  if (cursor < text.length) {
    segments.push({ text: text.slice(cursor) });
  }
  // Guarantee callers always get the full text back even with no links.
  if (segments.length === 0) {
    segments.push({ text });
  }
  return segments;
}

/** Whether any of the given spans linkify the given activity text. */
export function hasActivityLinks(text: string, spans: LinkSpan[]): boolean {
  return linkifyActivityText(text, spans).some(segment => segment.span !== undefined);
}

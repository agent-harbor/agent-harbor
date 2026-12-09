// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Click-to-open-file linkification for WebUI activity text.
 *
 * The executor's eager path resolver ships a **source map** — a batch of link
 * spans delivered as `SessionEvent::LinkSpans` (see
 * `specs/Clickable-Identifiers.md`). This module turns an activity event's
 * text plus its activity spans into a list of render segments: plain-text runs
 * interleaved with linked runs, each carrying the resolved target(s), and web
 * addresses when the caller has them. The WebUI renders those segments as
 * links — it never scans activity text for paths itself.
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
 * A web address inside a text: its `[start, end)` UTF-16 offsets and the URL
 * it opens. File links travel as {@link LinkSpan}s; a URL has no workspace
 * target, so it is a span of its own kind.
 */
export interface UrlSpan {
  /** Inclusive start offset. */
  start: number;
  /** Exclusive end offset. */
  end: number;
  /** The address to open; only `http:` and `https:` become links. */
  url: string;
}

/**
 * Whether `url` is an address a link may open: an absolute `http:` or `https:`
 * URL. Anything else (`javascript:`, `data:`, a relative path) stays text, so
 * a span can never turn into script.
 */
export function isWebUrl(url: string): boolean {
  try {
    const protocol = new URL(url).protocol;
    return protocol === 'http:' || protocol === 'https:';
  } catch {
    return false;
  }
}

/**
 * One run of an activity text: plain text, a file link with its target(s), or
 * a web address.
 *
 * At most one of `span` and `url` is present. A file run always has at least
 * one target (zero-target spans are never emitted, per the resolver contract).
 */
export interface LinkSegment {
  /** The substring of the original text this run covers. */
  text: string;
  /** The link span for a file run; absent otherwise. */
  span?: LinkSpan;
  /** The address for a web-address run; absent otherwise. */
  url?: string;
}

/**
 * Split an activity event's `text` into render segments using its activity link
 * spans and, optionally, its web-address spans. Only {@link SPAN_ACTIVITY} spans
 * with at least one target, and {@link UrlSpan}s whose address
 * {@link isWebUrl}, with a valid, non-empty `[start, end)` range inside the
 * text become links; everything else renders as plain text. Overlapping links
 * are resolved left-to-right (the earliest-starting link wins; later overlaps
 * are dropped).
 */
export function linkifyActivityText(
  text: string,
  spans: LinkSpan[],
  urls: readonly UrlSpan[] = [],
): LinkSegment[] {
  const inText = (start: number, end: number) => start >= 0 && end <= text.length && start < end;
  const links: { start: number; end: number; span?: LinkSpan; url?: string }[] = [
    ...spans
      .filter(
        span =>
          span.kind === SPAN_ACTIVITY && span.targets.length > 0 && inText(span.start, span.end),
      )
      .map(span => ({ start: span.start, end: span.end, span })),
    ...urls
      .filter(link => isWebUrl(link.url) && inText(link.start, link.end))
      .map(link => ({ start: link.start, end: link.end, url: link.url })),
  ].sort((a, b) => a.start - b.start);

  const segments: LinkSegment[] = [];
  let cursor = 0;
  for (const link of links) {
    // Skip links that overlap a previously emitted link run.
    if (link.start < cursor) continue;
    if (link.start > cursor) {
      segments.push({ text: text.slice(cursor, link.start) });
    }
    const run = text.slice(link.start, link.end);
    segments.push(link.span ? { text: run, span: link.span } : { text: run, url: link.url! });
    cursor = link.end;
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

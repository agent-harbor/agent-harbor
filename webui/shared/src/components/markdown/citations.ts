/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Normalisation of structured chat-turn citations.
 *
 * Chat-history turns may carry a `citations` list extracted from the provider
 * page (url, title, the cited span or marker index). The payload is untrusted
 * and its exact field names may evolve, so this parser is deliberately
 * tolerant: it accepts the common spellings, ignores anything it does not
 * understand, and drops every entry whose URL is not an absolute http(s) URL.
 */

import { classifyHref } from './safe-url.js';
import { format, t } from '../../l10n';

/** "Sources": the heading of a turn's footnotes and the name of its citation chips. */
export const sourcesLabel = (): string => format(t({ ctx: 'cited sources' })`Sources`);

/** A citation that is safe to render as an external source chip. */
export interface NormalizedCitation {
  /** Absolute http(s) URL (already normalised by the WHATWG URL parser). */
  url: string;
  /** Hostname without `www.`, shown so the user sees where a link goes. */
  domain: string;
  /** Page title, when the provider supplied one. */
  title?: string;
  /** Footnote / marker number the citation is referenced by in the text. */
  marker?: number;
  /** The cited text span, when supplied. */
  snippet?: string;
}

const URL_KEYS = ['url', 'href', 'link', 'uri', 'sourceUrl', 'source_url'] as const;
const TITLE_KEYS = ['title', 'name', 'label', 'sourceTitle', 'source_title'] as const;
const MARKER_KEYS = [
  'marker',
  'index',
  'markerIndex',
  'marker_index',
  'number',
  'ordinal',
] as const;
const SNIPPET_KEYS = ['span', 'citedText', 'cited_text', 'text', 'quote', 'snippet'] as const;

const MAX_TITLE_LENGTH = 200;
const MAX_SNIPPET_LENGTH = 300;
const MAX_CITATIONS = 100;

function firstString(record: Record<string, unknown>, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const value = record[key];
    if (typeof value === 'string' && value.trim().length > 0) return value.trim();
  }
  return undefined;
}

function firstMarker(record: Record<string, unknown>): number | undefined {
  for (const key of MARKER_KEYS) {
    const value = record[key];
    const parsed =
      typeof value === 'number'
        ? value
        : typeof value === 'string'
          ? Number.parseInt(value.replace(/[^\d]/g, ''), 10)
          : NaN;
    if (Number.isInteger(parsed) && parsed >= 0 && parsed < 10_000) return parsed;
  }
  return undefined;
}

function clip(text: string | undefined, max: number): string | undefined {
  if (text === undefined) return undefined;
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

/**
 * Turn an unknown `citations` value into a deduplicated list of safe
 * citations. Entries may be objects or bare URL strings.
 */
export function normalizeCitations(value: unknown): NormalizedCitation[] {
  if (!Array.isArray(value)) return [];
  const byUrl = new Map<string, NormalizedCitation>();

  for (const entry of value.slice(0, MAX_CITATIONS * 2)) {
    let record: Record<string, unknown>;
    if (typeof entry === 'string') record = { url: entry };
    else if (entry && typeof entry === 'object') record = entry as Record<string, unknown>;
    else continue;

    const classified = classifyHref(firstString(record, URL_KEYS));
    if (classified?.kind !== 'external') continue;

    const existing = byUrl.get(classified.href);
    const title = clip(firstString(record, TITLE_KEYS), MAX_TITLE_LENGTH);
    const marker = firstMarker(record);
    const snippet = clip(firstString(record, SNIPPET_KEYS), MAX_SNIPPET_LENGTH);
    if (existing) {
      // Several spans can cite the same source; keep the first marker and
      // fill in anything the first occurrence lacked.
      if (existing.title === undefined && title !== undefined) existing.title = title;
      if (existing.marker === undefined && marker !== undefined) existing.marker = marker;
      if (existing.snippet === undefined && snippet !== undefined) existing.snippet = snippet;
      continue;
    }
    if (byUrl.size >= MAX_CITATIONS) break;
    byUrl.set(classified.href, {
      url: classified.href,
      domain: classified.domain,
      ...(title !== undefined ? { title } : {}),
      ...(marker !== undefined ? { marker } : {}),
      ...(snippet !== undefined ? { snippet } : {}),
    });
  }

  return [...byUrl.values()].sort(
    (a, b) => (a.marker ?? Number.MAX_SAFE_INTEGER) - (b.marker ?? Number.MAX_SAFE_INTEGER),
  );
}

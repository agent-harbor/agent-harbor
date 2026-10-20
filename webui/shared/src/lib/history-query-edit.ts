// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Structured edits of history-sidebar query text.
 *
 * The advanced-search panel, the Clear action and the tag clicks of the
 * sidebar all edit the **same query text** the user types
 * (`specs/Encrypted-Chat-History-Database.md`, "Filter language and advanced
 * search in the history sidebar" → "Advanced search panel"). This module is
 * the one place that turns "set this key to these values" into new text.
 *
 * Edits are minimal: only the terms of the keys whose values actually change
 * are rewritten, in place, as their canonical serialization
 * ({@link serializeHistoryFilters}); every other term — other filters, free
 * text, and invalid terms the user has yet to fix — keeps its text and its
 * position. A key that had no term gets one after the last filter term, so
 * filters stay ahead of the free text as in canonical text.
 *
 * Like the parser, this module has no UI dependencies.
 */

import {
  HISTORY_QUERY_KEYS,
  emptyHistoryFilters,
  parseHistoryQuery,
  serializeHistoryFilters,
  type HistoryFilters,
  type HistoryQueryKey,
  type HistoryQueryParseOptions,
  type ParsedHistoryQuery,
} from './history-query.js';

/** A deep copy of `filters`, safe to mutate. */
export function cloneHistoryFilters(filters: HistoryFilters): HistoryFilters {
  const copy: HistoryFilters = {
    kind: [...filters.kind],
    provider: [...filters.provider],
    notProvider: [...filters.notProvider],
    account: [...filters.account],
    profile: [...filters.profile],
    origin: [...filters.origin],
    model: [...filters.model],
    has: [...filters.has],
  };
  if (filters.after) copy.after = { ...filters.after };
  if (filters.before) copy.before = { ...filters.before };
  return copy;
}

/**
 * The canonical text of one key's terms, or `''` when the key is unset.
 * `provider` covers both `provider:` and `-provider:`, because the panel
 * edits inclusion and exclusion of a provider as one control.
 */
function canonicalTermsFor(key: HistoryQueryKey, filters: HistoryFilters): string {
  const only = emptyHistoryFilters();
  switch (key) {
    case 'provider':
      only.provider = filters.provider;
      only.notProvider = filters.notProvider;
      break;
    case 'after':
    case 'before': {
      const bound = filters[key];
      if (bound) only[key] = bound;
      break;
    }
    default:
      only[key] = filters[key] as never;
  }
  return serializeHistoryFilters(only);
}

/**
 * Rewrites `text` so that its filters become `change(filters)`.
 *
 * `change` receives a mutable copy of the parsed filters. Date bounds are
 * serialized from their `value` (`YYYY-MM-DD` or e.g. `7d`), so a caller
 * setting one may leave `instant` empty; the parser resolves it again.
 *
 * Keys whose canonical text is unchanged are left exactly as typed (a
 * reordered or repeated `provider:` term stays as it is); a changed key's
 * terms are replaced by one canonical term at the position of its first term.
 * Terms are re-joined with single spaces.
 */
export function rewriteHistoryQuery(
  text: string,
  change: (filters: HistoryFilters) => void,
  options: HistoryQueryParseOptions = {},
): string {
  const parsed = parseHistoryQuery(text, options);
  const next = cloneHistoryFilters(parsed.filters);
  change(next);
  return replaceKeyTerms(text, parsed, next);
}

function replaceKeyTerms(text: string, parsed: ParsedHistoryQuery, next: HistoryFilters): string {
  const changed = new Map<HistoryQueryKey, string>();
  for (const key of HISTORY_QUERY_KEYS) {
    const after = canonicalTermsFor(key, next);
    if (after !== canonicalTermsFor(key, parsed.filters)) changed.set(key, after);
  }
  // Nothing to rewrite: the text stays exactly as typed, whitespace included.
  if (changed.size === 0) return text;

  // Each slot is the text of one term; a changed key's first term becomes its
  // replacement and its other terms are dropped.
  const slots: { text: string; isFilter: boolean }[] = [];
  const placed = new Set<HistoryQueryKey>();
  for (const term of parsed.terms) {
    if (term.type === 'filter' && changed.has(term.key)) {
      if (!placed.has(term.key)) {
        placed.add(term.key);
        slots.push({ text: changed.get(term.key) ?? '', isFilter: true });
      }
      continue;
    }
    // Invalid terms are filter-like (`key:…`): new terms go after them too.
    slots.push({ text: term.text, isFilter: term.type !== 'text' });
  }
  // Keys that gained their first term: after the last filter term, in
  // canonical key order (each insertion becomes the new last filter term).
  for (const [key, replacement] of changed) {
    if (placed.has(key) || replacement === '') continue;
    let at = 0;
    slots.forEach((slot, index) => {
      if (slot.isFilter) at = index + 1;
    });
    slots.splice(at, 0, { text: replacement, isFilter: true });
  }
  return slots
    .map(slot => slot.text)
    .filter(t => t !== '')
    .join(' ');
}

/**
 * The Clear action: removes every filter term — recognized or invalid — and
 * keeps the free text. Equivalent to
 * `serializeHistoryFilters(emptyHistoryFilters(), parsed.freeText)`.
 */
export function clearHistoryQueryFilters(
  text: string,
  options: HistoryQueryParseOptions = {},
): string {
  return parseHistoryQuery(text, options)
    .terms.filter(term => term.type === 'text')
    .map(term => term.text)
    .join(' ');
}

/** Keys a sidebar tag can add. */
export type HistoryTagKey = 'provider' | 'account' | 'profile';

function includesIgnoringCase(list: readonly string[], value: string): boolean {
  const needle = value.toLowerCase();
  return list.some(v => v.toLowerCase() === needle);
}

/**
 * Adds a tag's value to the query, as a click on a provider or account tag
 * of a sidebar item does. A value already present leaves the text unchanged;
 * a provider that was excluded (`-provider:`) is un-excluded and included.
 *
 * Values combine with the key's existing values as alternatives, exactly as
 * typing a second `account:` term would (the spec's "repeating a key is the
 * same as listing its values together").
 */
export function addHistoryQueryFilterValue(
  text: string,
  key: HistoryTagKey,
  value: string,
  options: HistoryQueryParseOptions = {},
): string {
  const trimmed = value.trim();
  if (trimmed === '') return text;
  return rewriteHistoryQuery(
    text,
    filters => {
      if (key === 'provider') {
        const provider = trimmed.toLowerCase();
        filters.notProvider = filters.notProvider.filter(p => p !== provider);
        if (!filters.provider.includes(provider)) filters.provider.push(provider);
        return;
      }
      if (!includesIgnoringCase(filters[key], trimmed)) filters[key].push(trimmed);
    },
    options,
  );
}

/** How the panel shows one provider: included, excluded, or neither. */
export type HistoryProviderState = 'include' | 'exclude' | 'none';

/** The panel state of `provider` under `filters`. */
export function historyProviderState(
  filters: HistoryFilters,
  provider: string,
): HistoryProviderState {
  const p = provider.toLowerCase();
  if (filters.provider.includes(p)) return 'include';
  if (filters.notProvider.includes(p)) return 'exclude';
  return 'none';
}

/** Sets the panel state of `provider` in `filters` (mutates). */
export function setHistoryProviderState(
  filters: HistoryFilters,
  provider: string,
  state: HistoryProviderState,
): void {
  const p = provider.toLowerCase();
  filters.provider = filters.provider.filter(v => v !== p);
  filters.notProvider = filters.notProvider.filter(v => v !== p);
  if (state === 'include') filters.provider.push(p);
  if (state === 'exclude') filters.notProvider.push(p);
}

/**
 * Adds or removes `value` in `list` (mutates), case-insensitively when
 * `ignoreCase` (as `account` and `profile` compare).
 */
export function toggleHistoryFilterValue(
  list: string[],
  value: string,
  selected: boolean,
  ignoreCase = false,
): void {
  const same = (v: string) => (ignoreCase ? v.toLowerCase() === value.toLowerCase() : v === value);
  const index = list.findIndex(same);
  if (selected && index < 0) list.push(value);
  if (!selected && index >= 0) list.splice(index, 1);
}

/** What the sidebar knows about a coding session it lists without the server. */
export interface LocalCodingSessionFacts {
  /** Provider or coding-agent name (`claude`, `codex`, …), when known. */
  provider?: string | undefined;
  /** Texts the free text is matched against (prompt, id, agent label). */
  searchTexts: readonly string[];
}

/**
 * Whether a coding session of the current task, which the sidebar lists from
 * the task itself rather than from `GET /api/v1/chat-history/sessions`,
 * belongs in the list under `query`.
 *
 * It mirrors the server's rules for what such a session can be shown to
 * satisfy and excludes it when a filter cannot be checked locally: it is a
 * `coding` session of origin `human`, has no account or profile, and the
 * sidebar has neither its model, its turns nor its timestamps — so any
 * `account`, `profile`, `model`, `has`, `after` or `before` filter excludes
 * it. Free text matches case-insensitively as a substring of any search
 * text, as the sidebar did before the filter language.
 */
export function historyQueryAdmitsLocalCodingSession(
  query: Pick<ParsedHistoryQuery, 'filters' | 'freeText'>,
  session: LocalCodingSessionFacts,
): boolean {
  const { filters } = query;
  if (filters.kind.length > 0 && !filters.kind.includes('coding')) return false;
  if (filters.origin.length > 0 && !filters.origin.includes('human')) return false;
  if (
    filters.account.length > 0 ||
    filters.profile.length > 0 ||
    filters.model.length > 0 ||
    filters.has.length > 0 ||
    filters.after ||
    filters.before
  ) {
    return false;
  }
  const provider = session.provider?.toLowerCase();
  if (filters.provider.length > 0 && (!provider || !filters.provider.includes(provider))) {
    return false;
  }
  if (provider && filters.notProvider.includes(provider)) return false;
  const text = query.freeText.trim().toLowerCase();
  if (text === '') return true;
  return session.searchTexts.some(t => t.toLowerCase().includes(text));
}

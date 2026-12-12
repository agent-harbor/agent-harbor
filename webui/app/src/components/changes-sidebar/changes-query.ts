/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The changes sidebar's filter box: the left sidebar's filter language
 * (`@agent-harbor/webui-shared/lib/filter-language`, one parser and one
 * completion for both sidebars) over the changes' keys (operator,
 * 2026-11-19):
 *
 * | key         | sigil | matches                                              |
 * |-------------|-------|------------------------------------------------------|
 * | `branch`    | `#`   | the branch a change, a group or a milestone is on    |
 * | `agent`     | `@`   | the session (agent) working on an AREQ or a branch   |
 * | `status`    | `!`   | an AREQ's stage, a milestone's or a test's status    |
 * | `repo`      |       | the repository                                       |
 * | `milestone` |       | a milestone's id or title                            |
 * | `path`      |       | a file's path (spec, test, source)                   |
 *
 * `-` negates any of them (`-#ux-home`, `-status:approved`). A filter on a key
 * an item does not carry leaves that item in (an AREQ has no branch); values
 * of one key are alternatives, matched as case-insensitive substrings; free
 * text matches every field. Pure.
 */

import {
  canonicalFilterQuery,
  parseFilterQuery,
  type FilterClause,
  type FilterLanguageSpec,
} from '@agent-harbor/webui-shared/lib/filter-language';
import type {
  Candidate,
  FilterCompletionLanguage,
} from '@agent-harbor/webui-shared/lib/history-completion';
import { format, t } from '@agent-harbor/webui-shared/l10n';

export const CHANGES_FILTER_KEYS = [
  'branch',
  'agent',
  'status',
  'repo',
  'milestone',
  'path',
] as const;
export type ChangesFilterKey = (typeof CHANGES_FILTER_KEYS)[number];

export const CHANGES_FILTER_SPEC: FilterLanguageSpec = {
  keys: CHANGES_FILTER_KEYS,
  sigils: { '#': 'branch', '@': 'agent', '!': 'status' },
  // Getters: the help follows the locale, unknown when this module loads. The
  // keys and sigils themselves are the filter language's, the same in every locale.
  describe: {
    get branch() {
      return format(t({ comment: '(#) is the filter shorthand for branch' })`Branch (#)`);
    },
    get agent() {
      return format(t({ comment: '(@) is the filter shorthand' })`Session working on it (@)`);
    },
    get status() {
      return format(
        t({ comment: '(!) is the filter shorthand' })`AREQ stage, milestone or test status (!)`,
      );
    },
    get repo() {
      return format(t({ ctx: 'filter key' })`Repository`);
    },
    get milestone() {
      return format(t`Milestone id or title`);
    },
    get path() {
      return format(t({ ctx: 'filter key' })`File path`);
    },
  },
};

/**
 * What an item offers the filter: its values per key, and its text for free
 * words. Generic over the keys, so another listing (the workspace index's)
 * matches with these same functions over its own keys.
 */
export interface FilterableItem<K extends string = ChangesFilterKey> {
  attrs: Partial<Record<K, readonly (string | null | undefined)[]>>;
  text: readonly (string | null | undefined)[];
}

/** A parsed changes query, ready to match items. */
export interface ChangesQuery {
  clauses: FilterClause[];
  words: string[];
}

export function parseChangesQuery(text: string): ChangesQuery {
  return parseListQuery(text, CHANGES_FILTER_SPEC);
}

/** A query in any listing's filter language (`spec`): its clauses and free words. */
export function parseListQuery(text: string, spec: FilterLanguageSpec): ChangesQuery {
  const parsed = parseFilterQuery(text, spec);
  return {
    clauses: parsed.clauses,
    words: parsed.freeText.toLowerCase().split(/\s+/).filter(Boolean),
  };
}

export const isEmptyChangesQuery = (q: ChangesQuery) =>
  q.clauses.length === 0 && q.words.length === 0;

const lower = (values: readonly (string | null | undefined)[]) =>
  values.filter((v): v is string => !!v).map(v => v.toLowerCase());

/** Whether one clause admits the item (a key it does not carry admits it). */
export function clauseAdmits<K extends string>(
  clause: FilterClause,
  item: FilterableItem<K>,
): boolean {
  const attr = item.attrs[clause.key as K];
  if (attr === undefined) return true;
  const have = lower(attr);
  const hit = clause.values.some(v => have.some(a => a.includes(v.toLowerCase())));
  return clause.negated ? !hit : hit;
}

/** Whether the free words all appear in the item's text. */
export function wordsMatch<K extends string>(
  words: readonly string[],
  item: FilterableItem<K>,
): boolean {
  if (words.length === 0) return true;
  const attrs = Object.values(item.attrs) as Array<readonly (string | null | undefined)[]>;
  const hay = lower([...item.text, ...attrs.flat()]).join('\n');
  return words.every(w => hay.includes(w));
}

/** Whether the whole query admits the item. */
export function queryAdmits<K extends string>(
  query: ChangesQuery,
  item: FilterableItem<K>,
): boolean {
  return query.clauses.every(c => clauseAdmits(c, item)) && wordsMatch(query.words, item);
}

/** The values the completion offers per key, with how many items carry each. */
export type ChangesFilterValues<K extends string = ChangesFilterKey> = Partial<
  Record<K, Candidate[]>
>;

/** Counts the values of `items` per key, most frequent first. */
export function changesFilterValues<K extends string = ChangesFilterKey>(
  items: readonly FilterableItem<K>[],
): ChangesFilterValues<K> {
  const counts = new Map<string, Map<string, number>>();
  for (const item of items) {
    const entries = Object.entries(item.attrs) as Array<
      [string, readonly (string | null | undefined)[] | undefined]
    >;
    for (const [key, values] of entries) {
      const byValue = counts.get(key) ?? new Map<string, number>();
      for (const value of new Set((values ?? []).filter((v): v is string => !!v))) {
        byValue.set(value, (byValue.get(value) ?? 0) + 1);
      }
      counts.set(key, byValue);
    }
  }
  const out: ChangesFilterValues<K> = {};
  for (const [key, byValue] of counts) {
    out[key as K] = [...byValue]
      .map(([value, count]) => ({ value, count }))
      .sort((a, b) => b.count - a.count || a.value.localeCompare(b.value));
  }
  return out;
}

/** The filter box's language: the shared completion over the changes' keys and values. */
export function changesCompletionLanguage(values: ChangesFilterValues): FilterCompletionLanguage {
  return listCompletionLanguage(CHANGES_FILTER_SPEC, values);
}

/** Any listing's filter box language: the shared completion over `spec`'s keys and `values`. */
export function listCompletionLanguage<K extends string>(
  spec: FilterLanguageSpec,
  values: ChangesFilterValues<K>,
): FilterCompletionLanguage {
  return {
    keys: spec.keys,
    describe: key => spec.describe?.[key],
    sigils: spec.sigils,
    parse: text => parseFilterQuery(text, spec),
    negatable: () => true,
    candidates: key => values[key as K] ?? [],
    fixedOrder: () => false,
    canonical: text => canonicalFilterQuery(text, parseFilterQuery(text, spec).terms),
  };
}

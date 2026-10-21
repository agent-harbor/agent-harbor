// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Tests of history-search completion (`history-completion.ts`) against
 * "Search box" in `specs/Encrypted-Chat-History-Database.md`, section
 * "Filter language and advanced search in the history sidebar". The facets
 * below are invented fixtures (example.test addresses).
 */

import { describe, expect, it } from 'vitest';

import {
  applyHistoryCompletion,
  computeHistoryCompletions,
  historyCompletionContext,
  normalizeHistoryFacets,
  rankHistoryCompletionCandidates,
  type HistoryCompletionOptions,
  type HistoryFacets,
} from './history-completion.js';
import { parseHistoryQuery } from './history-query.js';

const OPTIONS: HistoryCompletionOptions = {
  timeZone: 'UTC',
  now: new Date('2026-10-20T12:00:00Z'),
};

const FACETS: HistoryFacets = {
  providers: [
    { value: 'claude', count: 12 },
    { value: 'chatgpt', count: 7 },
    { value: 'codex', count: 3 },
  ],
  accounts: [
    { value: 'ada@example.test', provider: 'claude', count: 9 },
    { value: 'bo@example.test', provider: 'chatgpt', count: 7 },
    { value: 'alba@example.test', provider: 'chatgpt', count: 2 },
    { value: 'ada@example.test', provider: 'gemini', count: 1 },
  ],
  profiles: [
    { value: 'Profile 3', provider: 'claude', count: 4 },
    { value: 'work', provider: 'chatgpt', count: 6 },
  ],
  models: [
    { value: 'gpt-9', count: 5 },
    { value: 'claude-opus-9', count: 8 },
  ],
};

/** Completions with the cursor at the end of `text`. */
function complete(text: string, facets: HistoryFacets = FACETS) {
  return computeHistoryCompletions(text, text.length, facets, OPTIONS);
}

const labels = (text: string, facets?: HistoryFacets) =>
  complete(text, facets).items.map(i => i.label);

describe('history completion', () => {
  it('offers keys for a key prefix and inserts key:', () => {
    expect(labels('pro')).toEqual(['provider:', 'profile:']);
    expect(labels('a')).toEqual(['account:', 'after:']);
    // Free text that prefixes no key, whitespace and quoted phrases offer nothing.
    expect(labels('zebra')).toEqual([]);
    expect(labels('pro ')).toEqual([]);
    expect(labels('"pro')).toEqual([]);
    // Only provider can be negated.
    expect(labels('-p')).toEqual(['-provider:']);
    const [first] = complete('fix pro').items;
    expect(first).toBeDefined();
    expect(applyHistoryCompletion('fix pro', first!)).toEqual({
      text: 'fix provider:',
      cursor: 13,
    });
  });

  it('completes the key under the cursor, not the last term', () => {
    const text = 'ki flaky';
    const result = computeHistoryCompletions(text, 2, FACETS, OPTIONS);
    expect(result.items.map(i => i.label)).toEqual(['kind:']);
    expect(applyHistoryCompletion(text, result.items[0]!)).toEqual({
      text: 'kind: flaky',
      cursor: 5,
    });
  });

  it('offers enumerations in their own order and date starting points', () => {
    expect(labels('kind:')).toEqual(['coding', 'chat']);
    expect(labels('kind:c')).toEqual(['coding', 'chat']);
    expect(labels('kind:ch')).toEqual(['chat']);
    expect(labels('origin:')).toEqual(['human', 'ask']);
    expect(labels('has:a')).toEqual(['attachments']);
    expect(labels('after:')).toEqual(['7d', '30d', '1y', '2026-10-20']);
    expect(labels('before:3')).toEqual(['30d']);
    // A fully typed value is not offered again.
    expect(labels('kind:chat')).toEqual([]);
  });

  it('ranks facet values by count, prefix matches before substring matches', () => {
    expect(labels('provider:')).toEqual(['claude', 'chatgpt', 'codex', 'gemini', 'grok']);
    expect(labels('provider:c')).toEqual(['claude', 'chatgpt', 'codex']);
    expect(labels('model:')).toEqual(['claude-opus-9', 'gpt-9']);
    // "a" starts ada and alba, and occurs inside bo@example.test.
    expect(labels('account:a')).toEqual([
      'ada@example.test',
      'alba@example.test',
      'bo@example.test',
    ]);
    // Deterministic for any input order of equal counts.
    const ranked = rankHistoryCompletionCandidates(
      [
        { value: 'b', count: 1 },
        { value: 'a', count: 1 },
        { value: 'xa', count: 5 },
      ],
      'a',
    );
    expect(ranked.map(c => c.value)).toEqual(['a', 'xa']);
  });

  it('shows the provider beside accounts and merges an account seen with two providers', () => {
    const items = complete('account:ada').items;
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({
      label: 'ada@example.test',
      detail: 'claude, gemini',
      count: 10,
    });
  });

  it('narrows accounts and profiles by provider filters elsewhere in the query', () => {
    expect(labels('provider:chatgpt account:')).toEqual(['bo@example.test', 'alba@example.test']);
    expect(labels('account: provider:claude')).toEqual([]); // cursor at the end: provider term
    const text = 'account: provider:claude';
    const atAccount = computeHistoryCompletions(text, 'account:'.length, FACETS, OPTIONS);
    expect(atAccount.items.map(i => i.label)).toEqual(['ada@example.test']);
    expect(labels('-provider:chatgpt account:')).toEqual(['ada@example.test']);
    expect(labels('provider:claude profile:')).toEqual(['Profile 3']);
  });

  it('completes the next alternative after a comma, skipping values already listed', () => {
    expect(labels('provider:claude,')).toEqual(['chatgpt', 'codex', 'gemini', 'grok']);
    const text = 'provider:claude,co';
    const [item] = complete(text).items;
    expect(item?.label).toBe('codex');
    expect(applyHistoryCompletion(text, item!)).toEqual({
      text: 'provider:claude,codex',
      cursor: 21,
    });
  });

  it('quotes inserted values that need it and completes inside an open quote', () => {
    const [item] = complete('profile:Pro').items;
    expect(item?.insertText).toBe('"Profile 3"');
    const quoted = 'profile:"Pro';
    const ctx = historyCompletionContext(quoted, quoted.length, OPTIONS);
    expect(ctx).toMatchObject({ type: 'value', key: 'profile', prefix: 'Pro', start: 8 });
    const [inQuote] = complete(quoted).items;
    const applied = applyHistoryCompletion(quoted, inQuote!);
    expect(applied.text).toBe('profile:"Profile 3"');
    expect(parseHistoryQuery(applied.text, OPTIONS).filters.profile).toEqual(['Profile 3']);
  });

  it('reports the error of the invalid term under the cursor', () => {
    const result = complete('kind:robot');
    expect(result.items).toEqual([]);
    expect(result.error?.code).toBe('invalid_value');
    expect(result.error?.message).toContain('robot');
    expect(complete('colour:red').error?.code).toBe('unknown_key');
    expect(complete('kind:chat').error).toBeNull();
  });

  it('accepts only well-formed facets from the server', () => {
    expect(normalizeHistoryFacets(null)).toEqual({
      providers: [],
      accounts: [],
      profiles: [],
      models: [],
    });
    expect(
      normalizeHistoryFacets({
        providers: [{ value: 'claude', count: 1 }, { value: 2 }, 'x'],
        accounts: [{ value: 'ada@example.test', count: 1 }],
        models: 'nope',
      }),
    ).toEqual({
      providers: [{ value: 'claude', count: 1 }],
      accounts: [],
      profiles: [],
      models: [],
    });
  });

  it('limits the number of items', () => {
    expect(
      computeHistoryCompletions('provider:', 9, FACETS, { ...OPTIONS, limit: 2 }).items,
    ).toHaveLength(2);
  });
});

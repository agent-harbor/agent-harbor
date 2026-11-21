// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The shared filter language's shortcuts (specs/Encrypted-Chat-History-
 * Database.md, "Filter language and advanced search in the history sidebar",
 * amended 2026-11-19): the sigils, negation, the `?` key menu and alias.
 */

import { describe, expect, it } from 'vitest';

import {
  canonicalFilterQuery,
  compareNumeric,
  desugarFilterTerm,
  parseFilterQuery,
  parseNumericComparison,
  replaceFilterKey,
  type FilterLanguageSpec,
} from './filter-language';
import {
  applyHistoryCompletion,
  computeFilterCompletions,
  computeHistoryCompletions,
  emptyHistoryFacets,
  type FilterCompletionLanguage,
} from './history-completion';
import { canonicalHistoryQuery, parseHistoryQuery } from './history-query';

const SPEC: FilterLanguageSpec = {
  keys: ['branch', 'agent', 'status', 'path'],
  sigils: { '#': 'branch', '@': 'agent', '!': 'status' },
  describe: { branch: 'Branch', agent: 'Agent', status: 'Status', path: 'Path' },
};

const VALUES: Record<string, string[]> = {
  branch: ['manager-ux', 'ux-home'],
  agent: ['claude', 'codex'],
  status: ['blocked', 'p1', 'done'],
  path: [],
};

const LANGUAGE: FilterCompletionLanguage = {
  keys: SPEC.keys,
  describe: key => SPEC.describe?.[key],
  sigils: SPEC.sigils,
  parse: text => parseFilterQuery(text, SPEC),
  negatable: () => true,
  candidates: key => (VALUES[key] ?? []).map(value => ({ value })),
  fixedOrder: () => true,
  canonical: text => canonicalFilterQuery(text, parseFilterQuery(text, SPEC).terms),
};

const clauses = (text: string) => parseFilterQuery(text, SPEC).clauses;

describe('the filter language shortcuts (parser)', () => {
  it('reads each sigil as its key', () => {
    expect(clauses('#manager-ux')).toEqual([
      { key: 'branch', negated: false, values: ['manager-ux'] },
    ]);
    expect(clauses('@claude')).toEqual([{ key: 'agent', negated: false, values: ['claude'] }]);
    expect(clauses('!blocked !p1')).toEqual([
      { key: 'status', negated: false, values: ['blocked'] },
      { key: 'status', negated: false, values: ['p1'] },
    ]);
  });

  it('negates any term with -', () => {
    expect(clauses('-#ux-home -status:done')).toEqual([
      { key: 'branch', negated: true, values: ['ux-home'] },
      { key: 'status', negated: true, values: ['done'] },
    ]);
  });

  it('reads ?key:value exactly as key:value, and shows it canonical', () => {
    const typed = parseFilterQuery('?branch:ux-home', SPEC);
    expect(typed.clauses).toEqual(parseFilterQuery('branch:ux-home', SPEC).clauses);
    const term = typed.terms[0]!;
    expect(term.type === 'filter' && term.canonical).toBe('branch:ux-home');
    expect(LANGUAGE.canonical('fix ?branch:ux-home #manager-ux -@codex')).toBe(
      'fix branch:ux-home branch:manager-ux -agent:codex',
    );
  });

  it('a lone ? (or one choosing a key) is no search term', () => {
    const parsed = parseFilterQuery('login ? ?bra', SPEC);
    expect(parsed.freeText).toBe('login');
    expect(parsed.clauses).toEqual([]);
    expect(parsed.errors).toEqual([]);
    expect(parsed.terms.map(t => t.type)).toEqual(['text', 'pending', 'pending']);
    expect(LANGUAGE.canonical('login ?')).toBe('login');
    expect(desugarFilterTerm('?', SPEC.sigils)).toEqual({
      kind: 'pending',
      negated: false,
      keyPrefix: '',
    });
  });

  it('round-trips the canonical form through ?q=: it parses to the same filters', () => {
    const typed = '#manager-ux -!done "a phrase" @claude';
    const canonical = LANGUAGE.canonical(typed);
    expect(canonical).toBe('branch:manager-ux -status:done "a phrase" agent:claude');
    const q = new URLSearchParams({ q: canonical }).toString();
    const back = new URLSearchParams(q).get('q')!;
    expect(parseFilterQuery(back, SPEC).clauses).toEqual(parseFilterQuery(typed, SPEC).clauses);
    expect(LANGUAGE.canonical(back)).toBe(back);
  });

  it("an advanced panel's control edits the same terms", () => {
    expect(replaceFilterKey('fix !blocked #ux', SPEC, 'status', ['done'])).toBe(
      'status:done fix #ux',
    );
    expect(replaceFilterKey('status:done fix', SPEC, 'status', [])).toBe('fix');
  });

  it('the history: @ is the provider; # and ! are free text; - stays provider-only', () => {
    expect(parseHistoryQuery('@claude').filters.provider).toEqual(['claude']);
    expect(parseHistoryQuery('-@grok').filters.notProvider).toEqual(['grok']);
    expect(parseHistoryQuery('#tag !x').freeText).toBe('#tag !x');
    expect(canonicalHistoryQuery('?kind:chat @claude ?')).toBe('kind:chat provider:claude');
  });
});

describe('the filter language shortcuts (completion)', () => {
  const items = (text: string, cursor = text.length) =>
    computeFilterCompletions(text, cursor, LANGUAGE).items;

  it('? opens the menu of keys; choosing one writes key: without the ?', () => {
    const menu = items('fix ?');
    expect(menu.map(i => i.label)).toEqual(['branch:', 'agent:', 'status:', 'path:']);
    const next = applyHistoryCompletion('fix ?', menu[2]!);
    expect(next.text).toBe('fix status:');
    // ...and value completion continues.
    expect(items(next.text).map(i => i.label)).toEqual(['blocked', 'p1', 'done']);
    // `?st` narrows the menu.
    expect(items('?st').map(i => i.label)).toEqual(['status:']);
  });

  it('#, @ and ! open their value lists, and accepting writes the term canonical', () => {
    expect(items('#').map(i => i.label)).toEqual(['manager-ux', 'ux-home']);
    expect(items('@').map(i => i.label)).toEqual(['claude', 'codex']);
    expect(items('!').map(i => i.label)).toEqual(['blocked', 'p1', 'done']);
    const manager = items('#ma')[0]!;
    expect(applyHistoryCompletion('#ma', manager).text).toBe('branch:manager-ux');
    const negated = items('-@co')[0]!;
    expect(applyHistoryCompletion('-@co', negated).text).toBe('-agent:codex');
  });

  it('the history box: ? lists its keys, @ its providers', () => {
    const facets = { ...emptyHistoryFacets(), providers: [{ value: 'claude', count: 3 }] };
    const options = { timeZone: 'UTC', now: new Date('2026-11-19T00:00:00Z') };
    const keys = computeHistoryCompletions('?', 1, facets, options).items.map(i => i.label);
    expect(keys).toContain('kind:');
    expect(keys).toContain('provider:');
    const providers = computeHistoryCompletions('@', 1, facets, options).items;
    expect(providers[0]!.label).toBe('claude');
    expect(applyHistoryCompletion('@', providers[0]!).text).toBe('provider:claude');
  });
});

describe('the numeric comparison extension', () => {
  const spec: FilterLanguageSpec = {
    keys: ['prompt', 'dur', 'cost', 'size', 'tool'],
    sigils: {},
    numeric: { prompt: 'count', dur: 'duration', cost: 'usd', size: 'bytes' },
  };

  it('reads an operator, a number and the key unit', () => {
    const { clauses, errors } = parseFilterQuery(
      'prompt:>100k dur:<=2.5s cost:0.05 -size:>1mb tool:Bash',
      spec,
    );
    expect(errors).toEqual([]);
    expect(clauses.map(c => [c.key, c.negated, c.comparison])).toEqual([
      ['prompt', false, { op: '>', value: 100_000 }],
      ['dur', false, { op: '<=', value: 2500 }],
      ['cost', false, { op: '>=', value: 0.05 }],
      ['size', true, { op: '>', value: 1024 * 1024 }],
      ['tool', false, undefined],
    ]);
    expect(parseNumericComparison('cost', '$0.10', 'usd')).toEqual({
      ok: true,
      comparison: { op: '>=', value: 0.1 },
    });
    expect(parseNumericComparison('dur', '250', 'duration')).toEqual({
      ok: true,
      comparison: { op: '>=', value: 250 },
    });
  });

  it('refuses a value that is not a comparison, naming an example', () => {
    const { errors } = parseFilterQuery('prompt:lots dur:>10parsecs', spec);
    expect(errors.map(e => e.message)).toEqual([
      'prompt: takes a comparison such as prompt:>100k',
      'dur: takes a comparison such as dur:>10s',
    ]);
  });

  it('compares, and an unknown value never matches', () => {
    expect(compareNumeric({ op: '>', value: 10 }, 11)).toBe(true);
    expect(compareNumeric({ op: '>', value: 10 }, 10)).toBe(false);
    expect(compareNumeric({ op: '<=', value: 10 }, 10)).toBe(true);
    expect(compareNumeric({ op: '=', value: 10 }, 10)).toBe(true);
    expect(compareNumeric({ op: '<', value: 10 }, undefined)).toBe(false);
  });
});

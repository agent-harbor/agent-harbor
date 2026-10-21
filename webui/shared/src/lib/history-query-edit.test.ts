// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Tests of the structured query edits behind the advanced-search panel, the
 * Clear action and sidebar tag clicks (`history-query-edit.ts`), against
 * "Advanced search panel" in `specs/Encrypted-Chat-History-Database.md`. All
 * values are invented fixtures.
 */

import { describe, expect, it } from 'vitest';

import { parseHistoryQuery, type HistoryQueryParseOptions } from './history-query.js';
import {
  addHistoryQueryFilterValue,
  clearHistoryQueryFilters,
  historyProviderState,
  historyQueryAdmitsLocalCodingSession,
  rewriteHistoryQuery,
  setHistoryProviderState,
  toggleHistoryFilterValue,
} from './history-query-edit.js';

const OPTIONS: HistoryQueryParseOptions = {
  timeZone: 'UTC',
  now: new Date('2026-10-20T12:00:00Z'),
};

const rewrite = (text: string, change: Parameters<typeof rewriteHistoryQuery>[1]) =>
  rewriteHistoryQuery(text, change, OPTIONS);

describe('history query edits (panel <-> query)', () => {
  it('rewrites only the changed key, in place', () => {
    expect(
      rewrite('flaky provider:claude kind:chat test', f => {
        f.kind = ['coding'];
      }),
    ).toBe('flaky provider:claude kind:coding test');
    // Unchanged keys keep their typed spelling and order, repeated terms included.
    expect(
      rewrite('PROVIDER:Claude has:citations provider:grok', f => {
        f.has = [];
      }),
    ).toBe('PROVIDER:Claude provider:grok');
    // No change at all leaves the text verbatim.
    expect(rewrite('  kind:chat   x ', () => undefined)).toBe('  kind:chat   x ');
  });

  it('merges a changed key repeated across terms into one canonical term', () => {
    expect(
      rewrite('provider:claude notes provider:grok', f => {
        setHistoryProviderState(f, 'gemini', 'include');
      }),
    ).toBe('provider:claude,grok,gemini notes');
  });

  it('adds a new key after the last filter term, ahead of the free text', () => {
    expect(
      rewrite('kind:chat flaky test', f => {
        f.account = ['ada@example.test'];
      }),
    ).toBe('kind:chat account:ada@example.test flaky test');
    expect(
      rewrite('flaky', f => {
        f.has = ['citations'];
        f.kind = ['chat'];
      }),
    ).toBe('kind:chat has:citations flaky');
  });

  it('writes negation, comma alternatives, quoting and dates', () => {
    const text = rewrite('', f => {
      setHistoryProviderState(f, 'claude', 'include');
      setHistoryProviderState(f, 'chatgpt', 'include');
      setHistoryProviderState(f, 'grok', 'exclude');
      f.profile = ['Profile 3'];
      f.after = { value: '2026-10-01', instant: '' };
    });
    expect(text).toBe(
      'provider:claude,chatgpt -provider:grok profile:"Profile 3" after:2026-10-01',
    );
    const parsed = parseHistoryQuery(text, OPTIONS);
    expect(parsed.errors).toEqual([]);
    expect(parsed.filters.after?.instant).toBe('2026-10-01T00:00:00Z');
    expect(historyProviderState(parsed.filters, 'Grok')).toBe('exclude');
    expect(historyProviderState(parsed.filters, 'claude')).toBe('include');
    expect(historyProviderState(parsed.filters, 'gemini')).toBe('none');
    // Turning the exclusion off removes the -provider: term.
    expect(
      rewrite(text, f => {
        setHistoryProviderState(f, 'grok', 'none');
        delete f.after;
      }),
    ).toBe('provider:claude,chatgpt profile:"Profile 3"');
  });

  it('keeps invalid terms the user has yet to fix', () => {
    expect(
      rewrite('colour:red kind:robot fix', f => {
        f.kind = ['chat'];
      }),
    ).toBe('colour:red kind:robot kind:chat fix');
  });

  it('Clear removes every filter term and keeps the free text', () => {
    expect(
      clearHistoryQueryFilters(
        'flaky provider:claude -provider:grok "exact phrase" colour:red test',
        OPTIONS,
      ),
    ).toBe('flaky "exact phrase" test');
    expect(clearHistoryQueryFilters('kind:chat', OPTIONS)).toBe('');
  });

  it('tag clicks add a value once and un-exclude a provider', () => {
    expect(addHistoryQueryFilterValue('', 'account', 'ada@example.test', OPTIONS)).toBe(
      'account:ada@example.test',
    );
    expect(
      addHistoryQueryFilterValue(
        'fix account:ADA@example.test',
        'account',
        'ada@example.test',
        OPTIONS,
      ),
    ).toBe('fix account:ADA@example.test');
    expect(addHistoryQueryFilterValue('fix', 'provider', 'ChatGPT', OPTIONS)).toBe(
      'provider:chatgpt fix',
    );
    expect(addHistoryQueryFilterValue('-provider:grok', 'provider', 'grok', OPTIONS)).toBe(
      'provider:grok',
    );
    expect(addHistoryQueryFilterValue('x', 'profile', '  ', OPTIONS)).toBe('x');
  });

  it('toggles multi-select values', () => {
    const list = ['Work'];
    toggleHistoryFilterValue(list, 'work', true, true);
    expect(list).toEqual(['Work']);
    toggleHistoryFilterValue(list, 'home', true, true);
    toggleHistoryFilterValue(list, 'WORK', false, true);
    expect(list).toEqual(['home']);
    toggleHistoryFilterValue(list, 'Home', false);
    expect(list).toEqual(['home']);
  });
});

describe('local coding sessions under a query', () => {
  const session = { provider: 'claude', searchTexts: ['Fix the flaky login test', 'sess-1'] };
  const admits = (q: string) =>
    historyQueryAdmitsLocalCodingSession(parseHistoryQuery(q, OPTIONS), session);

  it('applies the filters a local coding session can be checked against', () => {
    expect(admits('')).toBe(true);
    expect(admits('kind:coding')).toBe(true);
    expect(admits('kind:chat')).toBe(false);
    expect(admits('kind:chat,coding')).toBe(true);
    expect(admits('provider:claude')).toBe(true);
    expect(admits('provider:CLAUDE,codex')).toBe(true);
    expect(admits('provider:codex')).toBe(false);
    expect(admits('-provider:claude')).toBe(false);
    expect(admits('-provider:codex')).toBe(true);
    expect(admits('origin:human')).toBe(true);
    expect(admits('origin:ask')).toBe(false);
    expect(admits('flaky')).toBe(true);
    expect(admits('LOGIN')).toBe(true);
    expect(admits('payments')).toBe(false);
  });

  it('excludes the session for filters it cannot satisfy locally', () => {
    for (const q of [
      'account:ada@example.test',
      'profile:work',
      'model:claude',
      'has:citations',
      'after:7d',
      'before:2026-01-01',
    ]) {
      expect(admits(q), q).toBe(false);
    }
    expect(
      historyQueryAdmitsLocalCodingSession(parseHistoryQuery('provider:claude', OPTIONS), {
        searchTexts: [],
      }),
    ).toBe(false);
  });

  it('ignores invalid terms, so a typo narrows nothing', () => {
    expect(admits('colour:red kind:robot')).toBe(true);
  });
});

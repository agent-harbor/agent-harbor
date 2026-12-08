// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests of the WebUI's reading of the session-search language. No mocks:
// the parser and completion are pure functions over the real catalogue file,
// and the conformance fixtures are the same file the Rust crate's test reads.

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { applyHistoryCompletion } from './history-completion';
import {
  SESSION_SEARCH_CATALOGUE,
  SESSION_SEARCH_KEYS,
  SESSION_SEARCH_SCOPE_KEYS,
  SESSION_SEARCH_SIGILS,
  canonicalSessionSearchQuery,
  computeSessionSearchCompletions,
  isUrlShaped,
  parseSessionSearchQuery,
  type SessionSearchTerm,
} from './session-search-query';

const here = dirname(fileURLToPath(import.meta.url));
// webui/shared/src/lib -> repo root -> the crate's fixtures.
const fixturePath = resolve(
  here,
  '../../../../crates/ah-search-query/tests/fixtures/session_query_conformance.json',
);

/** UTF-16 offset in `input` -> Unicode scalar offset (the fixtures' unit). */
function scalarOffset(input: string, utf16: number): number {
  return Array.from(input.slice(0, utf16)).length;
}

/** A term in the fixtures' shape (shared with the Rust test). */
function normalizeTerm(input: string, term: SessionSearchTerm): Record<string, unknown> {
  const span = { start: scalarOffset(input, term.start), end: scalarOffset(input, term.end) };
  switch (term.type) {
    case 'pending':
      return { type: 'pending', ...span };
    case 'text':
      return { type: 'text', ...span, kind: term.term.kind, text: term.term.text };
    case 'exclusion':
      return { type: 'exclusion', ...span, kind: term.term.kind, text: term.term.text };
    case 'scope':
      return {
        type: 'scope',
        ...span,
        key: term.key,
        canonical: term.canonical,
        ...(term.term ? { kind: term.term.kind, text: term.term.text } : {}),
      };
    case 'filter':
      return {
        type: 'filter',
        ...span,
        key: term.key,
        negated: term.negated,
        values: term.values,
        canonical: term.canonical,
      };
    case 'invalid':
      return {
        type: 'invalid',
        ...span,
        code: term.error.code,
        operator: term.error.operator,
        position: scalarOffset(input, term.error.position),
      };
  }
}

interface ConformanceCase {
  query: string;
  terms: Record<string, unknown>[];
}

describe('session-search conformance fixtures (shared with crates/ah-search-query)', () => {
  const fixture = JSON.parse(readFileSync(fixturePath, 'utf8')) as { cases: ConformanceCase[] };

  it('has cases', () => {
    expect(fixture.cases.length).toBeGreaterThan(50);
  });

  for (const testCase of fixture.cases) {
    it(`parses ${JSON.stringify(testCase.query)}`, () => {
      const { terms } = parseSessionSearchQuery(testCase.query);
      expect(terms.map(t => normalizeTerm(testCase.query, t))).toEqual(testCase.terms);
    });
  }
});

describe('the catalogue', () => {
  it('puts the scope keys first, in the order of HSS-AREQ7', () => {
    expect(SESSION_SEARCH_SCOPE_KEYS).toEqual([
      'title',
      'session',
      'content',
      'issue',
      'milestone',
    ]);
    expect(SESSION_SEARCH_KEYS.slice(0, 5)).toEqual(SESSION_SEARCH_SCOPE_KEYS);
  });

  it('maps @ to agent and # to branch, and leaves ! as text', () => {
    expect(SESSION_SEARCH_SIGILS).toEqual({ '@': 'agent', '#': 'branch' });
  });

  it('describes every key', () => {
    for (const spec of SESSION_SEARCH_CATALOGUE.keys) expect(spec.description).not.toBe('');
  });
});

describe('the ? menu', () => {
  it('lists the scope keys first, and accepting one writes key: without the ?', () => {
    const result = computeSessionSearchCompletions('?', 1, {}, 100);
    expect(result.context?.type).toBe('key');
    const labels = result.items.map(i => i.label);
    expect(labels).toEqual(SESSION_SEARCH_KEYS.map(k => `${k}:`));
    expect(labels.slice(0, 5)).toEqual(['title:', 'session:', 'content:', 'issue:', 'milestone:']);
    const first = result.items[0]!;
    expect(first.detail).toBe('Search session titles');
    expect(applyHistoryCompletion('?', first)).toEqual({ text: 'title:', cursor: 6 });
  });

  it('narrows by what follows the ?', () => {
    const labels = computeSessionSearchCompletions('?s', 2, {}, 100).items.map(i => i.label);
    expect(labels).toEqual(['session:', 'source:', 'since:', 'sort:']);
  });

  it('offers only negatable keys after -', () => {
    const labels = computeSessionSearchCompletions('-?', 2, {}, 100).items.map(i => i.label);
    expect(labels).not.toContain('-title:');
    expect(labels).not.toContain('-after:');
    expect(labels).not.toContain('-role:');
    expect(labels).toContain('-agent:');
  });

  it('completes a typed key prefix', () => {
    const labels = computeSessionSearchCompletions('ti', 2).items.map(i => i.label);
    expect(labels).toEqual(['title:']);
  });

  it('completes enumerated values and date starting points', () => {
    expect(computeSessionSearchCompletions('source:', 7).items.map(i => i.label)).toEqual([
      'native',
      'imported',
      'chat',
      'browser',
    ]);
    expect(computeSessionSearchCompletions('since:', 6).items.map(i => i.label)).toEqual([
      '7d',
      '30d',
      '1y',
    ]);
  });

  it('completes the values the hub knows and writes a sigil term canonically', () => {
    const values = {
      agent: [
        { value: 'codex', count: 3 },
        { value: 'claude-code', count: 9 },
      ],
    };
    const items = computeSessionSearchCompletions('@c', 2, values).items;
    expect(items.map(i => i.label)).toEqual(['claude-code', 'codex']);
    expect(applyHistoryCompletion('@c', items[0]!).text).toBe('agent:claude-code');
  });

  it('reports the error of the term under the cursor', () => {
    const result = computeSessionSearchCompletions('fix.*test', 3);
    expect(result.error?.code).toBe('regex_unsupported');
  });
});

describe('?key: is key:', () => {
  for (const [alias, plain] of [
    ['?title:flaky', 'title:flaky'],
    ['?host:home-pc', 'host:home-pc'],
    ['-?agent:codex', '-agent:codex'],
    ['?Since:7D', 'since:7D'],
  ] as const) {
    it(`${alias} parses as ${plain}`, () => {
      const strip = (input: string) =>
        parseSessionSearchQuery(input).terms.map(t => {
          const n = normalizeTerm(input, t);
          delete n['start'];
          delete n['end'];
          return n;
        });
      expect(strip(alias)).toEqual(strip(plain));
    });
  }
});

describe('canonical form', () => {
  it('writes sigils and aliases out and drops a pending ?', () => {
    expect(canonicalSessionSearchQuery('@codex ?title:x #main ? flaky')).toBe(
      'agent:codex title:x branch:main flaky',
    );
    expect(canonicalSessionSearchQuery('title: flaky')).toBe('title: flaky');
  });
});

describe('exclusion (-term)', () => {
  it('reads the term after - as a positive term would match, and keeps -key: a filter', () => {
    const { terms, errors } = parseSessionSearchQuery('flaky -"wip commit" -migrat* -host:a');
    expect(errors).toEqual([]);
    expect(terms.map(t => t.type)).toEqual(['text', 'exclusion', 'exclusion', 'filter']);
    expect(terms[1]).toMatchObject({ term: { kind: 'phrase', text: 'wip commit' } });
    expect(terms[2]).toMatchObject({ term: { kind: 'prefix', text: 'migrat' } });
    expect(terms[3]).toMatchObject({ key: 'host', negated: true });
  });

  it('round-trips in canonical form', () => {
    expect(canonicalSessionSearchQuery('flaky -draft')).toBe('flaky -draft');
    expect(canonicalSessionSearchQuery('@codex -draft ?')).toBe('agent:codex -draft');
  });

  it('refuses a query of exclusions alone, at each -', () => {
    const { errors } = parseSessionSearchQuery('-draft -wip');
    expect(errors.map(e => [e.code, e.operator, e.position])).toEqual([
      ['exclusion_only', '-', 0],
      ['exclusion_only', '-', 7],
    ]);
    expect(errors[0]?.message).toContain('-draft only excludes');
  });

  it('reports the error of the excluded term under the cursor', () => {
    expect(computeSessionSearchCompletions('flaky -fix.*test', 10).error?.code).toBe(
      'regex_unsupported',
    );
  });
});

describe('UTF-16 positions in the box', () => {
  it('counts code units for spans and positions', () => {
    const input = '😀 a.*';
    const [, term] = parseSessionSearchQuery(input).terms;
    expect(term?.type).toBe('invalid');
    if (term?.type === 'invalid') {
      expect(term.start).toBe(3);
      expect(term.error.position).toBe(4);
    }
  });
});

describe('URLs are text', () => {
  const pr = 'https://github.com/example-org/ledger/pull/4242';

  it('reads a URL-shaped term as literal text, never a key or a regular expression', () => {
    for (const url of [
      pr,
      'http://github.com/example-org/ledger/pull/4242',
      'https://example.com/a.*b?x=[1-2]|y#$frag',
      'git+ssh://host/repo.git',
    ]) {
      expect(isUrlShaped(url)).toBe(true);
      const { terms, errors } = parseSessionSearchQuery(url);
      expect(errors).toEqual([]);
      expect(terms).toHaveLength(1);
      expect(terms[0]).toMatchObject({ type: 'text', term: { kind: 'url', text: url } });
    }
    expect(canonicalSessionSearchQuery(`retry ${pr}`)).toBe(`retry ${pr}`);
  });

  it('keeps url: a key and the near misses keys', () => {
    expect(parseSessionSearchQuery(`url:${pr}`).terms[0]).toMatchObject({
      type: 'filter',
      key: 'url',
      values: [pr],
    });
    for (const near of ['https:', 'https:/x', 'https://', `-${pr}`, `?${pr}`, 'ht_tp://x']) {
      expect(isUrlShaped(near)).toBe(false);
    }
    expect(parseSessionSearchQuery('https:').errors[0]?.code).toBe('unknown_key');
  });

  it('sends a URL beside a filter', () => {
    const { terms } = parseSessionSearchQuery(`@codex ${pr}`);
    expect(terms.map(t => t.type)).toEqual(['filter', 'text']);
  });
});

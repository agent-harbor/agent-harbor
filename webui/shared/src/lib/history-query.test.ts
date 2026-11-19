// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Tests of the history-sidebar filter language (`history-query.ts`), against
 * `specs/Encrypted-Chat-History-Database.md`, section "Filter language and
 * advanced search in the history sidebar". All accounts, profiles and model
 * ids below are invented fixtures.
 */

import { describe, expect, it } from 'vitest';

import {
  emptyHistoryFilters,
  historyQueryToRestParams,
  parseHistoryQuery,
  serializeHistoryFilters,
  type HistoryFilters,
  type HistoryQueryParseOptions,
  type ParsedHistoryQuery,
} from './history-query.js';

const FIXED: HistoryQueryParseOptions = {
  timeZone: 'UTC',
  now: new Date('2026-10-18T12:00:00Z'),
};

function parse(input: string, options: HistoryQueryParseOptions = FIXED): ParsedHistoryQuery {
  return parseHistoryQuery(input, options);
}

function filters(overrides: Partial<HistoryFilters>): HistoryFilters {
  return { ...emptyHistoryFilters(), ...overrides };
}

/** Parses a query that must be free of errors. */
function parseValid(input: string, options: HistoryQueryParseOptions = FIXED): ParsedHistoryQuery {
  const parsed = parse(input, options);
  expect(parsed.errors, `errors in ${JSON.stringify(input)}`).toEqual([]);
  return parsed;
}

describe('history query parser', () => {
  it('query_parser_covers_every_key_and_rule', () => {
    // Each key on its own.
    expect(parseValid('kind:chat').filters).toEqual(filters({ kind: ['chat'] }));
    expect(parseValid('kind:coding').filters).toEqual(filters({ kind: ['coding'] }));
    expect(parseValid('provider:claude').filters).toEqual(filters({ provider: ['claude'] }));
    expect(parseValid('provider:codex').filters).toEqual(filters({ provider: ['codex'] }));
    expect(parseValid('account:dana@example.test').filters).toEqual(
      filters({ account: ['dana@example.test'] }),
    );
    expect(parseValid('profile:work').filters).toEqual(filters({ profile: ['work'] }));
    expect(parseValid('origin:human').filters).toEqual(filters({ origin: ['human'] }));
    expect(parseValid('origin:ask').filters).toEqual(filters({ origin: ['ask'] }));
    expect(parseValid('model:gpt-9').filters).toEqual(filters({ model: ['gpt-9'] }));
    expect(parseValid('after:2026-10-01').filters).toEqual(
      filters({ after: { value: '2026-10-01', instant: '2026-10-01T00:00:00Z' } }),
    );
    expect(parseValid('before:2026-11-01').filters).toEqual(
      filters({ before: { value: '2026-11-01', instant: '2026-11-01T00:00:00Z' } }),
    );
    expect(parseValid('has:citations').filters).toEqual(filters({ has: ['citations'] }));
    expect(parseValid('has:attachments').filters).toEqual(filters({ has: ['attachments'] }));

    // Relative dates in every unit (FIXED.now is 2026-10-18 in UTC).
    const rel = (v: string) => parseValid(`after:${v}`).filters.after;
    expect(rel('7d')).toEqual({ value: '7d', instant: '2026-10-11T00:00:00Z' });
    expect(rel('4w')).toEqual({ value: '4w', instant: '2026-09-20T00:00:00Z' });
    expect(rel('6m')).toEqual({ value: '6m', instant: '2026-04-18T00:00:00Z' });
    expect(rel('1y')).toEqual({ value: '1y', instant: '2025-10-18T00:00:00Z' });
    expect(rel('0d')).toEqual({ value: '0d', instant: '2026-10-18T00:00:00Z' });
    expect(rel('07D')).toEqual({ value: '7d', instant: '2026-10-11T00:00:00Z' });
    // Months and years clamp the day: Mar 31 - 1m is Feb 28; Feb 29 - 1y is Feb 28.
    const at = (iso: string) => ({ timeZone: 'UTC', now: new Date(iso) });
    expect(parseValid('after:1m', at('2026-03-31T09:00:00Z')).filters.after?.instant).toBe(
      '2026-02-28T00:00:00Z',
    );
    expect(parseValid('after:1y', at('2028-02-29T09:00:00Z')).filters.after?.instant).toBe(
      '2027-02-28T00:00:00Z',
    );

    // A filter term is rendered as a chip with its exact span.
    const chip = parseValid('hello -provider:grok');
    expect(chip.terms).toEqual([
      { type: 'text', start: 0, end: 5, text: 'hello' },
      {
        type: 'filter',
        start: 6,
        end: 20,
        text: '-provider:grok',
        key: 'provider',
        negated: true,
        values: ['grok'],
        canonical: '-provider:grok',
      },
    ]);

    // Quoting: spaces, escapes, quoted alternatives.
    expect(parseValid('profile:"Profile 3"').filters.profile).toEqual(['Profile 3']);
    expect(parseValid('profile:"say \\"hi\\" \\\\ now"').filters.profile).toEqual([
      'say "hi" \\ now',
    ]);
    expect(parseValid('profile:"Profile 3",Default').filters.profile).toEqual([
      'Profile 3',
      'Default',
    ]);
    expect(parseValid('profile:"Profile 3" tail').freeText).toBe('tail');

    // Commas are alternatives; different keys combine (AND) as separate lists.
    const combined = parseValid('provider:claude,gemini kind:chat origin:human,ask has:citations');
    expect(combined.filters).toEqual(
      filters({
        provider: ['claude', 'gemini'],
        kind: ['chat'],
        origin: ['human', 'ask'],
        has: ['citations'],
      }),
    );

    // Negation of provider; a negated and a plain provider coexist.
    expect(parseValid('-provider:grok,gemini provider:claude').filters).toEqual(
      filters({ provider: ['claude'], notProvider: ['grok', 'gemini'] }),
    );

    // Repeating a key is the same as listing its values together; duplicates collapse.
    expect(parseValid('provider:claude provider:gemini provider:claude').filters).toEqual(
      parseValid('provider:claude,gemini').filters,
    );
    expect(parseValid('has:citations has:attachments').filters.has).toEqual([
      'citations',
      'attachments',
    ]);
    expect(parseValid('model:gpt model:claude-').filters.model).toEqual(['gpt', 'claude-']);

    // Case: keys and enumerated values are case-insensitive and normalized;
    // provider is lower-cased; account and profile keep the typed spelling
    // (the server matches them case-insensitively) and collapse case variants.
    expect(parseValid('KIND:Chat Origin:ASK HAS:Citations PROVIDER:Claude').filters).toEqual(
      filters({ kind: ['chat'], origin: ['ask'], has: ['citations'], provider: ['claude'] }),
    );
    expect(
      parseValid('Account:Dana@Example.test account:dana@example.TEST').filters.account,
    ).toEqual(['Dana@Example.test']);
    expect(parseValid('profile:Work PROFILE:work').filters.profile).toEqual(['Work']);
    expect(parseValid('AFTER:7D').filters.after?.value).toBe('7d');

    // Prefix rule of model: the value is kept verbatim as a prefix, never
    // completed or validated against a list, and sent as `model=<prefix>`.
    const model = parseValid('model:claude-op');
    expect(model.filters.model).toEqual(['claude-op']);
    expect(historyQueryToRestParams(model)).toEqual({ model: 'claude-op' });

    // Free text: words go to q unchanged, including quoted phrases, a
    // leading `-` without a key, and colons that do not follow a key.
    const text = parseValid('fix "flaky test" -draft 12:30 kind:chat Résumé');
    expect(text.freeText).toBe('fix "flaky test" -draft 12:30 Résumé');
    expect(text.filters).toEqual(filters({ kind: ['chat'] }));
    expect(parseValid('   ').freeText).toBe('');
    expect(parseValid('').terms).toEqual([]);

    // REST mapping of every parameter.
    const all = parseValid(
      'needle kind:chat provider:claude,gemini -provider:grok account:dana@example.test ' +
        'profile:"Profile 3" origin:ask model:gpt-9 after:2026-10-01 before:2026-11-01 has:citations',
    );
    expect(historyQueryToRestParams(all, { limit: 100 })).toEqual({
      q: 'needle',
      kind: 'chat',
      provider: 'claude,gemini',
      not_provider: 'grok',
      account: 'dana@example.test',
      profile: 'Profile 3',
      origin: 'agent_ask',
      model: 'gpt-9',
      after: '2026-10-01T00:00:00Z',
      before: '2026-11-01T00:00:00Z',
      has: 'citations',
      limit: '100',
    });
    expect(historyQueryToRestParams(parseValid('origin:human,ask'))).toEqual({
      origin: 'human,agent_ask',
    });
    expect(historyQueryToRestParams(parseValid(''))).toEqual({});

    // Canonical serialization: fixed key order, one term per key, quoting.
    expect(serializeHistoryFilters(all.filters, all.freeText)).toBe(
      'kind:chat provider:claude,gemini -provider:grok account:dana@example.test ' +
        'profile:"Profile 3" origin:ask model:gpt-9 after:2026-10-01 before:2026-11-01 ' +
        'has:citations needle',
    );
    // Clear keeps the free text.
    expect(serializeHistoryFilters(emptyHistoryFilters(), all.freeText)).toBe('needle');

    // An unknown time zone is a caller bug and throws.
    expect(() => parseHistoryQuery('x', { timeZone: 'Not/AZone' })).toThrow(RangeError);
  });

  it('query_parser_dates_cross_month_and_dst', () => {
    const ny = (nowIso: string): HistoryQueryParseOptions => ({
      timeZone: 'America/New_York',
      now: new Date(nowIso),
    });
    const resolve = (query: string, options: HistoryQueryParseOptions) => {
      const parsed = parseValid(query, options);
      return {
        after: parsed.filters.after?.instant,
        before: parsed.filters.before?.instant,
      };
    };

    // DST ends in New York on 2026-11-01 at 02:00 (EDT -4 -> EST -5).
    // 2026-11-03T15:00Z is Nov 3, 10:00 EST. Seven days back is Oct 27, whose
    // midnight is still EDT; one day back is Nov 2, already EST. Both cross
    // the month boundary (Nov -> Oct) or the DST change.
    const fallBack = ny('2026-11-03T15:00:00Z');
    expect(resolve('after:7d', fallBack).after).toBe('2026-10-27T04:00:00Z');
    expect(resolve('after:1w', fallBack).after).toBe('2026-10-27T04:00:00Z');
    expect(resolve('before:1d', fallBack).before).toBe('2026-11-02T05:00:00Z');
    expect(resolve('before:2d', fallBack).before).toBe('2026-11-01T04:00:00Z');
    expect(resolve('after:1m', fallBack).after).toBe('2026-10-03T04:00:00Z');

    // The viewer's local date differs from the UTC date: 2026-04-01T02:00Z is
    // still Mar 31, 22:00 EDT in New York. One month back is Feb 31, clamped
    // to Feb 28 (EST); thirty days back is Mar 1 (EST), across the Mar 8
    // spring-forward change; three weeks back is Mar 10 (EDT).
    const evening = ny('2026-04-01T02:00:00Z');
    expect(resolve('after:1m', evening).after).toBe('2026-02-28T05:00:00Z');
    expect(resolve('after:30d', evening).after).toBe('2026-03-01T05:00:00Z');
    expect(resolve('after:3w', evening).after).toBe('2026-03-10T04:00:00Z');
    expect(resolve('before:0d', evening).before).toBe('2026-03-31T04:00:00Z');

    // DST starts in New York on 2026-03-08 at 02:00: Mar 8 begins in EST,
    // Mar 9 in EDT.
    const springForward = ny('2026-03-09T16:00:00Z');
    expect(resolve('after:1d', springForward).after).toBe('2026-03-08T05:00:00Z');
    expect(resolve('after:0d', springForward).after).toBe('2026-03-09T04:00:00Z');

    // Absolute dates name local days too: `after` inclusive, `before`
    // exclusive, so this range is exactly October in New York.
    const october = resolve('after:2026-10-01 before:2026-11-01', fallBack);
    expect(october).toEqual({ after: '2026-10-01T04:00:00Z', before: '2026-11-01T04:00:00Z' });
    const inRange = (iso: string) =>
      Date.parse(iso) >= Date.parse(october.after ?? '') &&
      Date.parse(iso) < Date.parse(october.before ?? '');
    expect(inRange('2026-10-01T04:00:00Z')).toBe(true); // Oct 1, 00:00 EDT
    expect(inRange('2026-11-01T03:59:59Z')).toBe(true); // Oct 31, 23:59:59 EDT
    expect(inRange('2026-10-01T03:59:59Z')).toBe(false); // Sep 30, 23:59:59 EDT
    expect(inRange('2026-11-01T04:00:00Z')).toBe(false); // Nov 1, 00:00 EDT
    expect(resolve('after:2026-11-02', fallBack).after).toBe('2026-11-02T05:00:00Z');

    // A zone east of UTC. Sofia leaves DST on 2026-10-25 (EEST +3 -> EET +2).
    // 2026-10-31T22:30Z is already Nov 1, 00:30 in Sofia while UTC is still
    // on Oct 31.
    const sofia = { timeZone: 'Europe/Sofia', now: new Date('2026-10-31T22:30:00Z') };
    expect(resolve('after:0d', sofia).after).toBe('2026-10-31T22:00:00Z');
    expect(resolve('after:1m', sofia).after).toBe('2026-09-30T21:00:00Z');
    expect(resolve('after:7d', sofia).after).toBe('2026-10-24T21:00:00Z');

    // A zone whose DST change may fall at midnight (Chile, early September
    // and early April): the bound is the first instant of the local day
    // whether midnight is skipped, repeated or ordinary.
    const santiagoDay = new Intl.DateTimeFormat('en-CA', {
      timeZone: 'America/Santiago',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    });
    for (const day of ['2026-09-05', '2026-09-06', '2026-09-07', '2026-04-04', '2026-04-05']) {
      const instant = resolve(`after:${day}`, {
        timeZone: 'America/Santiago',
        now: new Date('2026-10-18T12:00:00Z'),
      }).after;
      const ms = Date.parse(instant ?? '');
      expect(santiagoDay.format(new Date(ms)), day).toBe(day);
      expect(santiagoDay.format(new Date(ms - 1000)) < day, day).toBe(true);
    }
  });

  it('query_parser_reports_errors_with_spans', () => {
    const input =
      'alpha colour:red -kind:chat kind:banana provider:claude origin:robot,human ' +
      'has:links after:2026-02-30 before:7x after:1d,2d model: account:a,,b ' +
      'profile:a"b" profile:"x"y beta after:3d after:4d profile:"never closed';
    const parsed = parse(input);

    const offending = [
      ['colour:red', 'unknown_key'],
      ['-kind:chat', 'negation_unsupported'],
      ['kind:banana', 'invalid_value'],
      ['origin:robot,human', 'invalid_value'],
      ['has:links', 'invalid_value'],
      ['after:2026-02-30', 'invalid_value'],
      ['before:7x', 'invalid_value'],
      ['after:1d,2d', 'single_value_key'],
      ['model:', 'missing_value'],
      ['account:a,,b', 'missing_value'],
      ['profile:a"b"', 'invalid_value'],
      ['profile:"x"y', 'invalid_value'],
      ['after:4d', 'single_value_key'],
      ['profile:"never closed', 'unterminated_quote'],
    ] as const;

    // Each error's span covers exactly its term and nothing else.
    expect(parsed.errors.map(e => [input.slice(e.start, e.end), e.code])).toEqual(offending);
    for (const error of parsed.errors) {
      expect(error.message.length).toBeGreaterThan(0);
      const term = parsed.terms.find(t => t.start === error.start);
      expect(term).toMatchObject({ type: 'invalid', end: error.end, error });
    }
    // Spans are exact even before the first term and around repeated spaces.
    const spaced = parse('  nope:1   kind:chat');
    expect(spaced.errors).toMatchObject([{ start: 2, end: 8, code: 'unknown_key' }]);
    // An unclosed quote runs to the end of the input, minus trailing spaces.
    expect(parse('kind:chat profile:"Profile 3  ').errors).toMatchObject([
      { start: 10, end: 28, code: 'unterminated_quote' },
    ]);

    // The offending terms are absent from both the filters and the free text;
    // valid terms around them still apply, so a typo narrows nothing.
    expect(parsed.freeText).toBe('alpha beta');
    expect(parsed.filters).toEqual(
      filters({
        provider: ['claude'],
        after: { value: '3d', instant: '2026-10-15T00:00:00Z' },
      }),
    );
    expect(historyQueryToRestParams(parsed)).toEqual({
      q: 'alpha beta',
      provider: 'claude',
      after: '2026-10-15T00:00:00Z',
    });

    // Commas cannot be part of a value (the REST API comma-joins
    // alternatives), even quoted.
    expect(parse('profile:"Work, home"').errors).toMatchObject([
      { start: 0, end: 20, code: 'invalid_value' },
    ]);
    // Out-of-range years are rejected rather than resolved.
    expect(parse('after:1969-12-31').errors).toMatchObject([{ code: 'invalid_value' }]);
    expect(parse('after:9999y').errors).toMatchObject([{ code: 'invalid_value' }]);
  });

  it('query_parser_round_trips', () => {
    const random = mulberry32(0x5eed);
    const options: HistoryQueryParseOptions = {
      timeZone: 'Europe/Sofia',
      now: new Date('2026-10-25T01:30:00Z'),
    };
    let nonTrivial = 0;
    for (let i = 0; i < 2000; i++) {
      const query = generateQuery(random);
      const first = parse(query, options);
      const canonical = serializeHistoryFilters(first.filters, first.freeText);
      const second = parse(canonical, options);
      const context = `${JSON.stringify(query)} -> ${JSON.stringify(canonical)}`;
      expect(second.errors, context).toEqual([]);
      expect({ filters: second.filters, freeText: second.freeText }, context).toEqual({
        filters: first.filters,
        freeText: first.freeText,
      });
      // Canonical text is a fixed point.
      expect(serializeHistoryFilters(second.filters, second.freeText), context).toBe(canonical);
      if (first.terms.some(t => t.type === 'filter')) nonTrivial++;
    }
    // Guard against a generator that produces only empty or invalid queries.
    expect(nonTrivial).toBeGreaterThan(1500);
  });
});

// =============================================================================
// Deterministic query generator for the round-trip corpus
// =============================================================================

type Random = () => number;

/** Mulberry32: a small seeded PRNG, so the corpus is identical on every run. */
function mulberry32(seed: number): Random {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function pick<T>(random: Random, items: readonly T[]): T {
  const item = items[Math.floor(random() * items.length)];
  if (item === undefined) throw new Error('pick from an empty list');
  return item;
}

function randomCase(random: Random, text: string): string {
  return [...text].map(ch => (random() < 0.3 ? ch.toUpperCase() : ch)).join('');
}

/** Writes a value the way a user might: bare when possible, else quoted. */
function writeValue(random: Random, value: string): string {
  const mustQuote = /[\s"\\,]/.test(value) || value.startsWith('"');
  if (!mustQuote && random() < 0.8) return value;
  return `"${value.replace(/[\\"]/g, ch => `\\${ch}`)}"`;
}

const OPEN_VALUES: Record<string, readonly string[]> = {
  provider: ['chatgpt', 'Claude', 'gemini', 'grok', 'codex', 'claude-code', 'GOOSE'],
  account: ['dana@example.test', 'Lee@Example.Test', 'ops-bot', 'ira+x@example.test'],
  profile: ['Default', 'Profile 3', 'work', 'Home  Office', 'tab\there', 'say "hi"', 'back\\slash'],
  model: ['gpt-9', 'claude-op', 'gemini-4-pro', 'grok-x', 'Ünï-model'],
};
const ENUM_VALUES: Record<string, readonly string[]> = {
  kind: ['coding', 'chat'],
  origin: ['human', 'ask'],
  has: ['citations', 'attachments'],
};
const DATE_VALUES = ['2026-10-01', '2026-02-28', '2024-02-29', '7d', '4w', '6m', '1y', '0d', '30D'];
const FREE_WORDS = [
  'needle',
  'fix',
  '"flaky test"',
  '-draft',
  '12:30',
  'Résumé',
  'a"b c"d',
  'naïve',
  '"open quote',
];
const INVALID_TERMS = [
  'colour:red',
  'kind:banana',
  'origin:robot',
  'has:links',
  '-model:x',
  'after:2026-13-01',
  'model:',
  'profile:"unterminated',
];

function generateTerm(random: Random): string {
  const roll = random();
  if (roll < 0.2) return pick(random, FREE_WORDS);
  if (roll < 0.27) return pick(random, INVALID_TERMS);
  const key = pick(random, [
    'kind',
    'provider',
    'account',
    'profile',
    'origin',
    'model',
    'after',
    'before',
    'has',
  ] as const);
  const typedKey = randomCase(random, key);
  if (key === 'after' || key === 'before') {
    return `${typedKey}:${randomCase(random, pick(random, DATE_VALUES))}`;
  }
  const count = 1 + Math.floor(random() * 3);
  const values: string[] = [];
  for (let i = 0; i < count; i++) {
    const enumeration = ENUM_VALUES[key];
    values.push(
      enumeration
        ? randomCase(random, pick(random, enumeration))
        : writeValue(random, pick(random, OPEN_VALUES[key] ?? [])),
    );
  }
  const negated = key === 'provider' && random() < 0.35 ? '-' : '';
  return `${negated}${typedKey}:${values.join(',')}`;
}

function generateQuery(random: Random): string {
  const count = Math.floor(random() * 7);
  const separators = [' ', '  ', '\t', ' \u00a0 '];
  const terms: string[] = [];
  for (let i = 0; i < count; i++) terms.push(generateTerm(random));
  return terms.map(t => t + pick(random, separators)).join('');
}

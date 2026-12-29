/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's inbox search against the server's own case table
 * (crates/ah-rest-api-contract/tests/fixtures/inbox_search_cases.json), which
 * the Rust matcher's tests read too: both answer every case as written. No
 * mocks: the cases are plain data and every function here is pure.
 *
 * @spec specs/Inbox-Prioritization.md#searching-the-inbox
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import type { InboxItem } from '@agent-harbor/rest-client';

import {
  inboxSearchMatcher,
  inboxSearchSubject,
  isInboxWhitespace,
  matchesInboxSearch,
  parseInboxSearch,
  quoteSearchValue,
  sessionSearchQuery,
  tagSearchQuery,
} from './inbox-search.js';

interface CaseItem {
  tags?: string[];
  session?: {
    id: string;
    title?: string;
    label?: string;
    handle?: { display: string; name: string };
  };
  taskId?: string;
  taskTitle?: string;
}

interface Table {
  parse: { query: string; terms: [string, string][] }[];
  cases: { name: string; query: string; item: CaseItem; matches: boolean }[];
  quote: { value: string; written: string }[];
}

const table = JSON.parse(
  readFileSync(
    fileURLToPath(
      new URL(
        '../../../../crates/ah-rest-api-contract/tests/fixtures/inbox_search_cases.json',
        import.meta.url,
      ),
    ),
    'utf8',
  ),
) as Table;

/** A real inbox item carrying the case's subject fields, so the item path is the one tested. */
function itemOf(fields: CaseItem): InboxItem {
  return {
    id: 'item-1',
    kind: 'async_feedback',
    priority: 'normal',
    effectivePriority: 'normal',
    position: 1,
    explanation: 'Normal priority · agent still working',
    enteredAt: '2026-12-23T10:00:00Z',
    ...(fields.tags ? { tags: fields.tags } : {}),
    ...(fields.session
      ? {
          session: {
            id: fields.session.id,
            agent: 'claude-code',
            status: 'running',
            ...(fields.session.title ? { title: fields.session.title } : {}),
            ...(fields.session.label ? { label: fields.session.label } : {}),
            ...(fields.session.handle
              ? {
                  handle: {
                    scope: 'host',
                    qualifier: fields.session.handle.display.split(':')[0] ?? '',
                    name: fields.session.handle.name,
                    display: fields.session.handle.display,
                  },
                }
              : {}),
          },
        }
      : {}),
    ...(fields.taskId ? { taskId: fields.taskId } : {}),
    ...(fields.taskTitle ? { taskTitle: fields.taskTitle } : {}),
  } as InboxItem;
}

describe('the inbox search agrees with the shared case table', () => {
  it('parses every query as the table says', () => {
    // Anti-vacuity: every term kind and the quoting rules are in the table.
    expect(table.parse.length).toBeGreaterThanOrEqual(8);
    for (const c of table.parse) {
      const got = parseInboxSearch(c.query).map(t => [t.kind, t.value]);
      expect(got, `parse of ${JSON.stringify(c.query)}`).toEqual(c.terms);
    }
  });

  it('answers every case as the table says', () => {
    const yes = table.cases.filter(c => c.matches).length;
    const no = table.cases.length - yes;
    expect(yes).toBeGreaterThanOrEqual(10);
    expect(no).toBeGreaterThanOrEqual(10);
    const failures = table.cases.filter(
      c =>
        matchesInboxSearch(parseInboxSearch(c.query), inboxSearchSubject(itemOf(c.item))) !==
        c.matches,
    );
    expect(failures.map(c => `${c.name}: ${c.query}`)).toEqual([]);
  });

  it('quotes every value as the table says, and the term parses back to it', () => {
    // Anti-vacuity: bare, spaced, quote, backslash and empty values.
    expect(table.quote.length).toBeGreaterThanOrEqual(6);
    for (const c of table.quote) {
      expect(quoteSearchValue(c.value), `quote of ${JSON.stringify(c.value)}`).toBe(c.written);
      const terms = parseInboxSearch(`tag:${c.written}`).map(t => [t.kind, t.value]);
      expect(terms).toEqual(c.value === '' ? [] : [['tag', c.value.toLowerCase()]]);
    }
  });
});

describe('the inbox whitespace', () => {
  it('is TAB..CR and the space separators, as the server says', () => {
    const yes = [0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x20, 0xa0, 0x1680, 0x202f, 0x205f, 0x3000];
    for (let c = 0x2000; c <= 0x200a; c++) yes.push(c);
    for (const c of yes) {
      expect(isInboxWhitespace(String.fromCodePoint(c)), c.toString(16)).toBe(true);
    }
    // JavaScript's `\s` or Rust's `is_whitespace` count these; the inbox does not.
    for (const c of [0x85, 0x2028, 0x2029, 0xfeff, 0x200b, 0x61, 0x23]) {
      expect(isInboxWhitespace(String.fromCodePoint(c)), c.toString(16)).toBe(false);
    }
  });
});

describe('pill queries', () => {
  it('a tag pill searches its tag exactly, quoted when it holds a space', () => {
    expect(tagSearchQuery('bios')).toBe('tag:bios');
    expect(tagSearchQuery('release gate')).toBe('tag:"release gate"');
    // A tag holding a quote is escaped, and its pill finds it (M2).
    expect(tagSearchQuery('say "hi"')).toBe('tag:"say \\"hi\\""');
    const quoted = itemOf({ tags: ['say "hi"'], session: { id: 's-1' } });
    const near = itemOf({ tags: ['say hi'], session: { id: 's-2' } });
    const byQuote = inboxSearchMatcher(tagSearchQuery('say "hi"'))!;
    expect(byQuote(quoted)).toBe(true);
    expect(byQuote(near)).toBe(false);
    const tagged = itemOf({ tags: ['release gate'], session: { id: 's-1' } });
    const other = itemOf({ tags: ['release'], session: { id: 's-2' } });
    const match = inboxSearchMatcher(tagSearchQuery('release gate'))!;
    expect(match(tagged)).toBe(true);
    expect(match(other)).toBe(false);
  });

  it('a session indicator searches the session id, or the task id of a sessionless item', () => {
    const a = itemOf({ session: { id: '420a67fa-aaaa' } });
    const b = itemOf({ session: { id: '420a67fa-bbbb' } });
    const match = inboxSearchMatcher(sessionSearchQuery(a)!)!;
    expect(match(a)).toBe(true);
    expect(match(b)).toBe(false);
    expect(sessionSearchQuery(itemOf({ taskId: 'task-77' }))).toBe('session:task-77');
    expect(sessionSearchQuery(itemOf({}))).toBeNull();
  });

  it('an empty query is no search', () => {
    expect(inboxSearchMatcher('  ')).toBeNull();
    expect(inboxSearchMatcher('tag:')).toBeNull();
  });
});

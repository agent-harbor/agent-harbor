/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the Markdown and citation helpers shared by the
 * chat-history backfill normalizers.
 *
 * No mocks: every function under test is pure.
 */

import { test, expect } from '@playwright/test';
import {
  CitationCollector,
  fencedCodeBlock,
  formatTurnsMarkdown,
  locateSpanEnd,
  normalizeLinkUrl,
  normalizeMarkdownLinks,
  safeInsertionPoint,
} from '../../chat-history/markdown.js';
import { markdownToTurns } from '../../chat-history/backfill.js';

test.describe('normalizeLinkUrl', () => {
  test('unwraps Google redirects and URL searches', () => {
    expect(
      normalizeLinkUrl('https://www.google.com/url?q=https://example.org/a%3Fb%3D1&sa=D'),
    ).toBe('https://example.org/a?b=1');
    expect(normalizeLinkUrl('https://www.google.com/url?url=https://example.org/x')).toBe(
      'https://example.org/x',
    );
    expect(normalizeLinkUrl('https://www.google.com/search?q=https://lg.example.net/')).toBe(
      'https://lg.example.net/',
    );
    expect(normalizeLinkUrl('https://www.google.co.uk/url?q=https://example.org/uk')).toBe(
      'https://example.org/uk',
    );
  });

  test('keeps real Google searches and non-http targets', () => {
    const search = 'https://www.google.com/search?q=terminal+multiplexer';
    expect(normalizeLinkUrl(search)).toBe(search);
    expect(normalizeLinkUrl('https://www.google.com/url?q=javascript:alert(1)')).toBe(
      'https://www.google.com/url?q=javascript:alert(1)',
    );
    expect(normalizeLinkUrl('mailto:someone@example.org')).toBe('mailto:someone@example.org');
    expect(normalizeLinkUrl('not a url')).toBe('not a url');
  });

  test('strips the ChatGPT tracking parameter only', () => {
    expect(normalizeLinkUrl('https://example.org/doc?utm_source=chatgpt.com')).toBe(
      'https://example.org/doc',
    );
    expect(normalizeLinkUrl('https://example.org/doc?page=2&utm_source=chatgpt.com#top')).toBe(
      'https://example.org/doc?page=2#top',
    );
    const other = 'https://example.org/doc?utm_source=newsletter';
    expect(normalizeLinkUrl(other)).toBe(other);
  });
});

test.describe('normalizeMarkdownLinks', () => {
  test('rewrites link targets outside fenced code only', () => {
    const md = [
      'See [the page](https://www.google.com/search?q=https://example.org/p) and',
      '[Wiki](https://en.wikipedia.org/wiki/Foo_(bar)).',
      '',
      '```md',
      '[kept](https://www.google.com/search?q=https://example.org/p)',
      '```',
    ].join('\n');
    const out = normalizeMarkdownLinks(md);
    expect(out).toContain('[the page](https://example.org/p)');
    expect(out).toContain('[Wiki](https://en.wikipedia.org/wiki/Foo_(bar))');
    expect(out).toContain('[kept](https://www.google.com/search?q=https://example.org/p)');
  });
});

test.describe('CitationCollector', () => {
  test('numbers sources by first use, deduplicates, and renders markers and sources', () => {
    const c = new CitationCollector();
    expect(c.add({ url: 'https://example.org/a?utm_source=chatgpt.com', title: 'Alpha' })).toBe(1);
    expect(c.add({ url: 'https://example.org/b', title: 'Beta [draft]' })).toBe(2);
    // Same target after normalization: the existing number, enriched.
    expect(c.add({ url: 'https://example.org/a', citedText: 'a claim' })).toBe(1);
    expect(c.add({ title: 'notes.md', kind: 'file' })).toBe(3);
    expect(c.markers([2, 1, 2, 3])).toBe(
      '[\\[2\\]](https://example.org/b)[\\[1\\]](https://example.org/a)\\[3\\]',
    );
    expect(c.citations).toEqual([
      { index: 1, url: 'https://example.org/a', title: 'Alpha', citedText: 'a claim' },
      { index: 2, url: 'https://example.org/b', title: 'Beta [draft]' },
      { index: 3, title: 'notes.md', kind: 'file' },
    ]);
    expect(c.finish('Body text.')).toBe(
      [
        'Body text.',
        '',
        '**Sources**',
        '',
        '1. [Alpha](https://example.org/a)',
        '2. [Beta \\[draft\\]](https://example.org/b)',
        '3. File: notes.md',
      ].join('\n'),
    );
  });

  test('adds nothing when no source was cited', () => {
    const c = new CitationCollector();
    expect(c.finish('  Just text.  ')).toBe('Just text.');
    expect(c.markers([1])).toBe('');
  });

  test('wraps destinations with spaces or parentheses', () => {
    const c = new CitationCollector();
    c.add({ url: 'https://example.org/a b', title: 'Spaced' });
    expect(c.markers([1])).toBe('[\\[1\\]](<https://example.org/a b>)');
  });
});

test.describe('insertion helpers', () => {
  test('locateSpanEnd prefers the occurrence nearest the reported offset', () => {
    const text = 'Run it. Then run it. Done.';
    expect(locateSpanEnd(text, 'run it.', 0)).toBe(text.indexOf('run it.') + 'run it.'.length);
    expect(locateSpanEnd(text, 'Run it.', 20)).toBe('Run it.'.length);
    expect(locateSpanEnd(text, 'absent', 0)).toBeUndefined();
    expect(locateSpanEnd(text, '   ', 0)).toBeUndefined();
  });

  test('safeInsertionPoint never splits a word or lands in fenced code', () => {
    const md = 'alpha beta\n\n```sh\necho hi\n```\n\ntail';
    expect(safeInsertionPoint(md, 2)).toBe(5);
    const inFence = md.indexOf('echo');
    expect(safeInsertionPoint(md, inFence)).toBe(md.indexOf('```\n\ntail') + 3);
    expect(safeInsertionPoint(md, 999)).toBe(md.length);
  });

  test('fencedCodeBlock outgrows backtick runs in the code', () => {
    expect(fencedCodeBlock('a ``` b', 'md')).toBe('````md\na ``` b\n````');
    expect(fencedCodeBlock('x\n')).toBe('```\nx\n```');
  });
});

test.describe('conversation Markdown', () => {
  test('formats turns and parses them back', () => {
    const md = formatTurnsMarkdown([
      { role: 'user', content: 'Line one\nLine two' },
      { role: 'assistant', content: '## Heading\n\n- item' },
      { role: 'assistant', content: '   ' },
    ]);
    expect(md).toBe('## User\n\nLine one\nLine two\n\n## Assistant\n\n## Heading\n\n- item');
    expect(markdownToTurns(md)).toEqual([
      { role: 'user', content: 'Line one\nLine two' },
      { role: 'assistant', content: '## Heading\n\n- item' },
    ]);
    expect(markdownToTurns('loose text')).toEqual([{ role: 'assistant', content: 'loose text' }]);
  });
});

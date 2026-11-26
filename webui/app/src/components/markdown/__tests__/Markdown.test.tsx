/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the untrusted-Markdown renderer and its Solid components.
 *
 * Everything runs against the real `marked`, `marked-footnote` and DOMPurify
 * in jsdom. The one mock is the Shiki highlighter module: loading Shiki's
 * grammars and WASM engine in jsdom is slow and irrelevant to what is tested
 * here (that highlighting is lazy, sanitized and only requested for fenced
 * blocks with a language), so it is replaced by a deterministic stub.
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, fireEvent, waitFor } from '@solidjs/testing-library';

import { renderMarkdownToSafeHtml } from '@agent-harbor/webui-shared/components/markdown/render-markdown';
import { classifyHref } from '@agent-harbor/webui-shared/components/markdown/safe-url';
import { normalizeCitations } from '@agent-harbor/webui-shared/components/markdown/citations';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import { CitationChips } from '@agent-harbor/webui-shared/components/markdown/CitationChips';

const { highlightCode } = vi.hoisted(() => ({
  highlightCode: vi.fn(
    async (code: string, lang?: string) =>
      `<pre class="shiki" style="--shiki-dark:#fff"><code><span class="line" onclick="alert(1)">${lang}:${code}</span><img src="https://evil.example/x.png"></code></pre>`,
  ),
}));
vi.mock('@agent-harbor/webui-shared/lib/syntax-highlighter', () => ({ highlightCode }));

function toDom(markdown: string): HTMLElement {
  const host = document.createElement('div');
  host.innerHTML = renderMarkdownToSafeHtml(markdown, { idPrefix: 't-' });
  return host;
}

describe('renderMarkdownToSafeHtml — sanitization', () => {
  it('never emits <script> or event handlers', () => {
    const dom = toDom(
      'Hi <script>alert(1)</script>\n\n<div onclick="alert(2)">x</div>\n\n<img src=x onerror=alert(3)>',
    );
    expect(dom.querySelector('script')).toBeNull();
    expect(dom.querySelector('img')).toBeNull();
    expect(dom.querySelector('[onclick]')).toBeNull();
    expect(dom.querySelector('[onerror]')).toBeNull();
    // Raw HTML is shown literally, not dropped silently.
    expect(dom.textContent).toContain('<script>alert(1)</script>');
    expect(dom.textContent).toContain('<div onclick="alert(2)">');
  });

  it('does not pass through raw HTML elements such as iframes, forms or styles', () => {
    const dom = toDom(
      '<iframe src="https://evil.example"></iframe>\n\n<form action="https://evil.example"><input name=p></form>\n\n<style>body{display:none}</style>',
    );
    expect(dom.querySelector('iframe, form, style, input:not([type=checkbox])')).toBeNull();
  });

  it.each([
    'javascript:alert(1)',
    'JAVASCRIPT:alert(1)',
    'java\tscript:alert(1)',
    ' javascript:alert(1)',
    'data:text/html,<script>alert(1)</script>',
    'vbscript:msgbox(1)',
    'file:///etc/passwd',
    '/tasks/other',
  ])('does not linkify %j', href => {
    const dom = toDom(`[click me](${href})`);
    expect(dom.querySelector('a')).toBeNull();
    expect(dom.textContent).toContain('click me');
  });

  it('removes javascript: hrefs from autolink syntax as well', () => {
    const dom = toDom('<javascript:alert(1)>');
    expect(dom.innerHTML).not.toMatch(/href="javascript/i);
  });

  it('opens external links in a new window without opener or referrer and shows the domain', () => {
    const dom = toDom('See [docs](https://www.Example.com/path?q=1).');
    const a = dom.querySelector('a')!;
    expect(a.getAttribute('href')).toBe('https://www.example.com/path?q=1');
    expect(a.getAttribute('target')).toBe('_blank');
    expect(a.getAttribute('rel')).toBe('noopener noreferrer nofollow');
    expect(a.getAttribute('title')).toContain('example.com');
  });

  it('autolinks bare URLs (GFM)', () => {
    const a = toDom('visit https://example.org/a now').querySelector('a')!;
    expect(a.getAttribute('href')).toBe('https://example.org/a');
    expect(a.getAttribute('target')).toBe('_blank');
  });

  it('replaces images with a placeholder that links to the image externally', () => {
    const dom = toDom('![chart](https://cdn.example.com/chart.png) ![local](./x.png)');
    expect(dom.querySelector('img')).toBeNull();
    const external = dom.querySelector<HTMLAnchorElement>('a.md-image')!;
    expect(external.getAttribute('href')).toBe('https://cdn.example.com/chart.png');
    expect(external.getAttribute('target')).toBe('_blank');
    expect(external.getAttribute('rel')).toBe('noopener noreferrer nofollow');
    expect(external.textContent).toContain('cdn.example.com');
    expect(external.textContent).toContain('chart');
    const local = dom.querySelector('.md-image-unavailable')!;
    expect(local.textContent).toContain('local');
    expect(local.querySelector('a')).toBeNull();
  });
});

describe('renderMarkdownToSafeHtml — GFM rendering', () => {
  it('renders tables inside a horizontal-scroll wrapper', () => {
    const dom = toDom('| Plan | Price |\n| --- | ---: |\n| Free | $0 |\n| Pro | $4 |');
    const table = dom.querySelector('.md-table-wrap > table')!;
    expect(table).not.toBeNull();
    expect(Array.from(table.querySelectorAll('th')).map(th => th.textContent)).toEqual([
      'Plan',
      'Price',
    ]);
    expect(table.querySelectorAll('tbody tr')).toHaveLength(2);
    expect(table.querySelector('td[align=right]')?.textContent).toBe('$0');
  });

  it('renders fenced code blocks with a language label and escaped content', () => {
    const dom = toDom('```ts\nconst a = "<b>";\n```');
    const block = dom.querySelector('.md-code')!;
    expect(block.getAttribute('data-md-code-lang')).toBe('ts');
    expect(block.querySelector('.md-code-lang')!.textContent).toBe('ts');
    expect(block.querySelector('pre > code')!.textContent).toBe('const a = "<b>";');
    expect(block.querySelector('b')).toBeNull();
  });

  it('renders headings, inline code, block quotes, strikethrough and task lists', () => {
    const dom = toDom('## Title\n\nUse `npm i`.\n\n> quoted\n\n~~gone~~\n\n- [x] done\n- [ ] todo');
    expect(dom.querySelector('h2')!.textContent).toBe('Title');
    expect(dom.querySelector('p > code')!.textContent).toBe('npm i');
    expect(dom.querySelector('blockquote')!.textContent).toContain('quoted');
    expect(dom.querySelector('del')!.textContent).toBe('gone');
    const boxes = dom.querySelectorAll<HTMLInputElement>('input[type=checkbox]');
    expect(boxes).toHaveLength(2);
    expect(boxes[0]!.checked).toBe(true);
    expect(Array.from(boxes).every(box => box.disabled)).toBe(true);
  });

  it('preserves single line breaks in plain text', () => {
    const dom = toDom('line one\nline two\n\nnext paragraph');
    expect(dom.querySelectorAll('p')).toHaveLength(2);
    expect(dom.querySelector('p')!.querySelectorAll('br')).toHaveLength(1);
  });

  it('renders GFM footnotes as numbered superscripts linking to a Sources list', () => {
    const dom = toDom(
      'Claim one[^a] and two[^b].\n\n[^a]: [Example](https://example.com/a)\n[^b]: Plain note.',
    );
    const refs = dom.querySelectorAll('sup > a[href^="#t-fn-"]');
    expect(Array.from(refs).map(a => a.textContent)).toEqual(['1', '2']);
    const section = dom.querySelector('section.md-footnotes')!;
    expect(section.querySelector('h2')!.textContent).toBe('Sources');
    const firstTarget = refs[0]!.getAttribute('href')!.slice(1);
    expect(section.querySelector(`li[id="${firstTarget}"]`)).not.toBeNull();
    expect(section.querySelector('a[href="https://example.com/a"]')!.getAttribute('target')).toBe(
      '_blank',
    );
  });

  it('renders numeric citation links as superscripts', () => {
    const dom = toDom('Fact [1](https://example.com/src).');
    const sup = dom.querySelector('sup.md-cite > a')!;
    expect(sup.textContent).toBe('1');
    expect(sup.getAttribute('title')).toContain('example.com');
  });
});

describe('stripProviderMarkers', () => {
  it('removes ChatGPT private-use citation markers', () => {
    const dom = toDom(
      'Claim. \uE200cite\uE202turn1search2\uE202turn1view0\uE201 Next\uE200entity\uE202["x"]\uE201.',
    );
    expect(dom.textContent).toBe('Claim. Next.\n');
  });
});

describe('classifyHref', () => {
  it('accepts http(s), mailto and fragment references only', () => {
    expect(classifyHref('https://a.example/x')?.kind).toBe('external');
    expect(classifyHref('mailto:alice@example.com')?.kind).toBe('mailto');
    expect(classifyHref('#t-fn-1')?.kind).toBe('fragment');
    expect(classifyHref('#bad"id')).toBeNull();
    expect(classifyHref('javascript:alert(1)')).toBeNull();
    expect(classifyHref('relative/path')).toBeNull();
    expect(classifyHref(undefined)).toBeNull();
  });
});

describe('normalizeCitations', () => {
  it('accepts tolerant field names, drops unsafe URLs, dedupes and orders by marker', () => {
    const result = normalizeCitations([
      { url: 'https://www.b.example/2', title: 'B', index: 2 },
      { href: 'https://a.example/1', name: 'A', marker: '[1]', citedText: 'quoted span' },
      { url: 'javascript:alert(1)', title: 'evil' },
      { url: 'https://www.b.example/2', title: 'dup' },
      'https://c.example/3',
      42,
      null,
    ]);
    expect(result.map(c => [c.marker, c.domain, c.title])).toEqual([
      [1, 'a.example', 'A'],
      [2, 'b.example', 'B'],
      [undefined, 'c.example', undefined],
    ]);
    expect(result[0]!.snippet).toBe('quoted span');
  });

  it('returns an empty list for non-arrays', () => {
    expect(normalizeCitations(undefined)).toEqual([]);
    expect(normalizeCitations({ url: 'https://a.example' })).toEqual([]);
  });
});

describe('<Markdown>', () => {
  beforeEach(() => highlightCode.mockClear());

  it('lazily highlights fenced blocks with a language and sanitizes the highlighter output', async () => {
    const { getByTestId } = render(() => (
      <Markdown source={'```rust\nfn main() {}\n```\n\n```\nplain\n```'} testId="md" />
    ));
    await waitFor(() => expect(highlightCode).toHaveBeenCalledTimes(1));
    expect(highlightCode).toHaveBeenCalledWith('fn main() {}', 'rust');
    const root = getByTestId('md');
    await waitFor(() => expect(root.querySelector('.shiki')).not.toBeNull());
    expect(root.querySelector('[onclick]')).toBeNull();
    expect(root.querySelector('img')).toBeNull();
  });

  it('copies code block text to the clipboard', async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const { getByTestId } = render(() => <Markdown source={'```\necho hi\n```'} testId="md" />);
    fireEvent.click(getByTestId('md').querySelector('[data-md-action=copy-code]')!);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('echo hi'));
  });

  it('gives each document distinct footnote ids', () => {
    const source = 'x[^1]\n\n[^1]: note';
    const { container } = render(() => (
      <>
        <Markdown source={source} />
        <Markdown source={source} />
      </>
    ));
    const ids = Array.from(container.querySelectorAll('[id]')).map(el => el.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});

describe('<CitationChips>', () => {
  it('renders safe citations as external chips showing domain and title', () => {
    const { getAllByTestId } = render(() => (
      <CitationChips
        citations={[
          { url: 'https://docs.example.com/page', title: 'Docs page', index: 1 },
          { url: 'javascript:alert(1)', title: 'evil' },
        ]}
      />
    ));
    const chips = getAllByTestId('citation-chip');
    expect(chips).toHaveLength(1);
    expect(chips[0]!.textContent).toContain('docs.example.com');
    expect(chips[0]!.textContent).toContain('Docs page');
    expect(chips[0]!.getAttribute('target')).toBe('_blank');
    expect(chips[0]!.getAttribute('rel')).toContain('noopener');
  });

  it('renders nothing without citations', () => {
    const { container } = render(() => <CitationChips citations={undefined} />);
    expect(container.querySelector('[data-testid=citation-chips]')).toBeNull();
  });
});

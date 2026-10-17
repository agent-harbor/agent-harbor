/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Gemini turns from the rendered conversation page, as Markdown.
 *
 * This is the fallback for when the `hNvQHb` read RPC (see
 * `chat-history/gemini.ts`) yields nothing. It converts the rendered HTML
 * back to GitHub-flavoured Markdown (https://github.github.com/gfm/) instead
 * of reading `textContent`, which would flatten paragraphs, lists, headings,
 * tables and code blocks into one run of text.
 *
 * The page structure it reads (observed on gemini.google.com):
 *
 * - `<user-query>` holds the prompt in `.query-text`, one
 *   `<p class="query-text-line">` per typed line, after a visually hidden
 *   "You said" label;
 * - `<model-response>` holds the reply in `.markdown-main-panel`, standard
 *   HTML for prose, lists and tables, with `<code-block>` components whose
 *   header (`.code-block-decoration`) names the language;
 * - a cited span ends with `<source-footnote><sup data-turn-source-index="N">`,
 *   followed by a `<sources-carousel-inline>` chip naming the source's site;
 *   the chip carries no URL, so DOM-derived citations have titles only.
 *
 * {@link extractGeminiDomTurns} runs inside the page (it is passed to
 * Playwright's `frame.evaluate`), so it must stay self-contained: no imports
 * and no references to anything outside its own body.
 */

import { escapeLinkText, normalizeMarkdownLinks, type NormalizedTurn } from './markdown.js';

/** One turn as extracted from the page. */
export interface GeminiDomTurn {
  role: 'user' | 'assistant';
  content: string;
  /** Sources by their on-page footnote number; DOM chips carry no URLs. */
  citations: Array<{ index: number; title?: string }>;
}

/** Extract all user and model turns of the loaded conversation, in page order. */
export function extractGeminiDomTurns(): GeminiDomTurn[] {
  const SKIP = new Set([
    'button',
    'mat-icon',
    'gem-icon',
    'gem-icon-button',
    'gem-popover',
    'mat-menu',
    'message-actions',
    'sources-list',
    'sensitive-memories-banner',
    'freemium-rag-disclaimer',
    'election-info-disclaimer',
    'finance-info-disclaimer',
    'chat-loading-animation',
    'script',
    'style',
    'svg',
    'template',
  ]);

  type Ctx = { citations: Map<number, string | undefined>; lastFootnote?: number };

  const fence = (code: string, lang: string): string => {
    const runs = code.match(/`+/g) ?? [];
    const longest = runs.reduce((m, r) => Math.max(m, r.length), 2);
    const f = '`'.repeat(longest + 1);
    return `\n\n${f}${lang}\n${code.endsWith('\n') ? code : `${code}\n`}${f}\n\n`;
  };
  const inlineCode = (code: string): string => {
    const runs = code.match(/`+/g) ?? [];
    const longest = runs.reduce((m, r) => Math.max(m, r.length), 0);
    const f = '`'.repeat(longest + 1);
    const pad = code.startsWith('`') || code.endsWith('`') ? ' ' : '';
    return `${f}${pad}${code}${pad}${f}`;
  };
  const wrap = (inner: string, mark: string): string => {
    const m = /^(\s*)([\s\S]*?)(\s*)$/.exec(inner);
    if (!m || !m[2]) return inner;
    return `${m[1]}${mark}${m[2]}${mark}${m[3]}`;
  };
  const indent = (text: string, by: string): string =>
    text
      .split('\n')
      .map((line, i) => (i === 0 || line === '' ? line : by + line))
      .join('\n');

  const children = (el: Node, ctx: Ctx): string =>
    Array.from(el.childNodes)
      .map(n => convert(n, ctx))
      .join('');

  const table = (el: Element, ctx: Ctx): string => {
    const rows = Array.from(el.querySelectorAll('tr'));
    if (rows.length === 0) return '';
    const cells = rows.map(r =>
      Array.from(r.querySelectorAll('th, td')).map(c =>
        children(c, ctx)
          .replace(/\s*\n\s*/g, ' ')
          .replace(/\|/g, '\\|')
          .trim(),
      ),
    );
    const width = cells.reduce((m, r) => Math.max(m, r.length), 0);
    const line = (r: string[]) =>
      `| ${Array.from({ length: width }, (_, i) => r[i] ?? '').join(' | ')} |`;
    const sep = `| ${Array.from({ length: width }, () => '---').join(' | ')} |`;
    return `\n\n${[line(cells[0]), sep, ...cells.slice(1).map(line)].join('\n')}\n\n`;
  };

  const list = (el: Element, ctx: Ctx, ordered: boolean): string => {
    const start = Number(el.getAttribute('start') || '1') || 1;
    const items = Array.from(el.children).filter(c => c.tagName.toLowerCase() === 'li');
    const lines = items.map((li, i) => {
      const marker = ordered ? `${start + i}. ` : '- ';
      const body = children(li, ctx)
        .replace(/\n{3,}/g, '\n\n')
        .trim();
      return marker + indent(body, ' '.repeat(marker.length));
    });
    return `\n\n${lines.join('\n')}\n\n`;
  };

  const convert = (node: Node, ctx: Ctx): string => {
    if (node.nodeType === Node.TEXT_NODE) {
      return (node.textContent ?? '').replace(/\s+/g, ' ');
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return '';
    const el = node as Element;
    const tag = el.tagName.toLowerCase();
    if (SKIP.has(tag) || el.classList.contains('cdk-visually-hidden')) return '';
    if ((el as HTMLElement).style?.display === 'none') return '';

    switch (tag) {
      case 'p':
        return `\n\n${children(el, ctx).trim()}\n\n`;
      case 'h1':
      case 'h2':
      case 'h3':
      case 'h4':
      case 'h5':
      case 'h6':
        return `\n\n${'#'.repeat(Number(tag[1]))} ${children(el, ctx).trim()}\n\n`;
      case 'br':
        return '\\\n';
      case 'hr':
        return '\n\n---\n\n';
      case 'strong':
      case 'b':
        return wrap(children(el, ctx), '**');
      case 'em':
      case 'i':
        return wrap(children(el, ctx), '*');
      case 's':
      case 'del':
        return wrap(children(el, ctx), '~~');
      case 'code':
        return inlineCode(el.textContent ?? '');
      case 'pre':
        return fence(el.textContent ?? '', '');
      case 'code-block': {
        const label = (el.querySelector('.code-block-decoration span')?.textContent ?? '').trim();
        const lang = /^[\w+#.-]+$/.test(label) ? label.toLowerCase() : '';
        const code =
          el.querySelector('code')?.textContent ?? el.querySelector('pre')?.textContent ?? '';
        return fence(code, lang);
      }
      case 'a': {
        const href = el.getAttribute('href') ?? '';
        const text = children(el, ctx).trim();
        if (!/^https?:/i.test(href)) return text;
        return `[${(text || href).replace(/([\\[\]])/g, '\\$1')}](${href.replace(/[\s()]/g, encodeURIComponent)})`;
      }
      case 'img': {
        const src = el.getAttribute('src') ?? '';
        const alt = (el.getAttribute('alt') ?? 'image').replace(/[[\]]/g, '');
        return /^https?:/i.test(src) ? `![${alt}](${src})` : `*[Image: ${alt}]*`;
      }
      case 'ul':
        return list(el, ctx, false);
      case 'ol':
        return list(el, ctx, true);
      case 'table':
        return table(el, ctx);
      case 'blockquote':
        return `\n\n${children(el, ctx)
          .trim()
          .split('\n')
          .map(l => `> ${l}`)
          .join('\n')}\n\n`;
      case 'source-footnote': {
        const n = Number(
          el.querySelector('[data-turn-source-index]')?.getAttribute('data-turn-source-index'),
        );
        if (!Number.isFinite(n) || n <= 0) return '';
        if (!ctx.citations.has(n)) ctx.citations.set(n, undefined);
        ctx.lastFootnote = n;
        return `\\[${n}\\]`;
      }
      case 'sources-carousel-inline':
      case 'source-inline-chip': {
        const title = el.querySelector('.source-title')?.textContent?.trim();
        if (ctx.lastFootnote !== undefined && title && !ctx.citations.get(ctx.lastFootnote)) {
          ctx.citations.set(ctx.lastFootnote, title);
        }
        return '';
      }
      default:
        return children(el, ctx);
    }
  };

  const finish = (md: string): string =>
    md
      .replace(/[ \t]+\n/g, '\n')
      .replace(/\n{3,}/g, '\n\n')
      .trim();

  const out: GeminiDomTurn[] = [];
  for (const turn of Array.from(document.querySelectorAll('user-query, model-response'))) {
    if (turn.tagName.toLowerCase() === 'user-query') {
      const lines = Array.from(turn.querySelectorAll('.query-text-line'));
      let text: string;
      if (lines.length > 0) {
        text = lines.map(l => (l.textContent ?? '').trim()).join('\n');
      } else {
        const q = (turn.querySelector('.query-text') ?? turn).cloneNode(true) as Element;
        q.querySelectorAll('.cdk-visually-hidden, button, mat-icon').forEach(e => e.remove());
        text = ((q as HTMLElement).innerText ?? q.textContent ?? '').trim();
      }
      if (text) out.push({ role: 'user', content: text, citations: [] });
      continue;
    }
    const panel =
      turn.querySelector('.markdown-main-panel') ?? turn.querySelector('message-content') ?? turn;
    const ctx: Ctx = { citations: new Map() };
    const content = finish(convert(panel, ctx));
    if (!content) continue;
    out.push({
      role: 'assistant',
      content,
      citations: Array.from(ctx.citations, ([index, title]) =>
        title ? { index, title } : { index },
      ),
    });
  }
  return out;
}

/**
 * Finish DOM-extracted turns in Node: unwrap redirect links and close each
 * reply with its sources list (titles only; the page does not expose URLs).
 */
export function normalizeGeminiDomTurns(turns: readonly GeminiDomTurn[]): NormalizedTurn[] {
  return turns.map(turn => {
    const body = normalizeMarkdownLinks(turn.content);
    if (turn.role === 'user' || turn.citations.length === 0) {
      return { role: turn.role, content: body };
    }
    const citations = [...turn.citations].sort((a, b) => a.index - b.index);
    const sources = citations
      .map(c => `${c.index}. ${escapeLinkText(c.title ?? 'Source')}`)
      .join('\n');
    return {
      role: turn.role,
      content: `${body}\n\n**Sources**\n\n${sources}`,
      citations: citations.map(c => ({ ...c })),
    };
  });
}

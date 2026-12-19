/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Untrusted Markdown -> sanitized HTML.
 *
 * Chat transcripts are untrusted: they contain LLM output that in turn quotes
 * web pages. The pipeline therefore has two independent layers:
 *
 * 1. `marked` (GitHub-flavoured Markdown, https://github.github.com/gfm/) with
 *    custom renderers that never pass raw HTML through (`html` tokens are
 *    escaped and shown as text), only emit links whose destination passed
 *    `classifyHref`, and never emit `<img>` (images become placeholders
 *    that link to the image externally, so opening a transcript cannot beacon
 *    to arbitrary hosts; the daemon's CSP `img-src 'self'` would block an
 *    inline remote image anyway).
 *    GFM footnotes come from `marked-footnote`.
 * 2. DOMPurify with a strict tag/attribute allowlist and a URI allowlist, as
 *    defence in depth against any renderer or extension bug.
 *
 * The output is a string intended for `innerHTML` on a container that the
 * `Markdown` component enhances afterwards (code highlighting, copy buttons,
 * footnote scrolling).
 */

import { Marked, Renderer, type Tokens } from 'marked';
import markedFootnote from 'marked-footnote';
import createDOMPurify, { type DOMPurify as DOMPurifyInstance } from 'dompurify';

import { sourcesLabel } from './citations.js';
import { classifyHref, escapeHtml, safeHttpUrl, displayDomain } from './safe-url.js';
import { currentLocalizer, format, t, useProvidedLocalizer } from '../../l10n';

/** A code block's "Copy" button text (also restored by `Markdown` after "Copied"). */
export const copyLabel = (): string => format(t({ ctx: 'verb' })`Copy`);

/** The badge and fallback label of an image placeholder. */
const imageLabel = (): string => format(t({ ctx: 'noun' })`Image`);

/**
 * The locale the renderer's own labels are formatted in: part of the cache
 * key, so a document rendered before a locale change is not served after it.
 */
function labelLocale(): string {
  return (useProvidedLocalizer() ?? currentLocalizer()).locale;
}

/** Options for {@link renderMarkdownToSafeHtml}. */
export interface RenderMarkdownOptions {
  /**
   * Prefix for every element id the renderer generates (footnotes). Several
   * Markdown documents share one page (one per chat turn), so each needs a
   * distinct prefix to keep ids and `#fragment` links unique.
   */
  idPrefix?: string;
  /**
   * Reflow paragraphs: a single line break is a space (CommonMark), for
   * text written hard-wrapped in a source file (a plan's Implementation
   * Details). Default false: line breaks are kept, as a typed prompt has them.
   */
  reflow?: boolean;
}

/** Tags the sanitizer keeps. Everything else (img, svg, iframe, form, style, script…) is dropped. */
const ALLOWED_TAGS = [
  'a',
  'blockquote',
  'br',
  'button',
  'code',
  'del',
  'div',
  'em',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'hr',
  'input',
  'kbd',
  'li',
  'ol',
  'p',
  'pre',
  's',
  'section',
  'span',
  'strong',
  'sub',
  'sup',
  'table',
  'tbody',
  'td',
  'th',
  'thead',
  'tr',
  'ul',
  'wbr',
];

const ALLOWED_ATTR = [
  'align',
  'aria-describedby',
  'aria-label',
  'aria-labelledby',
  'checked',
  'class',
  // Our own `dir="ltr"` on code (raw HTML never reaches the sanitizer unescaped).
  'dir',
  'disabled',
  'href',
  'id',
  'rel',
  'role',
  'start',
  'target',
  'title',
  'type',
];

let purifier: DOMPurifyInstance | null = null;

/**
 * Lazily create a DOMPurify instance bound to the current window, with hooks
 * that enforce our link and form-control policy on whatever survives the
 * allowlist.
 */
function getPurifier(): DOMPurifyInstance | null {
  if (purifier) return purifier;
  if (typeof window === 'undefined') return null;
  const instance = createDOMPurify(window);
  if (!instance.isSupported) return null;

  // DOMPurify's default URI policy already rejects `javascript:` and friends.
  // A custom ALLOWED_URI_REGEXP is deliberately NOT used: DOMPurify applies it
  // to every non-URI attribute value too (it would strip `align="right"` and
  // `type="checkbox"`). The narrower http(s)/mailto/#fragment policy for links
  // is enforced in this hook instead.
  instance.addHook('afterSanitizeAttributes', node => {
    if (node.tagName === 'A') {
      const classified = classifyHref(node.getAttribute('href'));
      if (!classified) {
        node.removeAttribute('href');
        node.removeAttribute('target');
        node.removeAttribute('rel');
        return;
      }
      if (classified.kind === 'fragment') {
        node.removeAttribute('target');
        return;
      }
      // External: never navigate the app window, never leak the opener or
      // the referrer to the destination.
      node.setAttribute('target', '_blank');
      node.setAttribute('rel', 'noopener noreferrer nofollow');
      if (!node.getAttribute('title')) {
        node.setAttribute('title', `${classified.domain} — ${classified.href}`);
      }
    } else if (node.tagName === 'INPUT') {
      // GFM task-list checkboxes are the only form control we render, and
      // they are read-only.
      if (node.getAttribute('type') !== 'checkbox') {
        node.remove();
        return;
      }
      node.setAttribute('disabled', '');
    } else if (node.tagName === 'BUTTON') {
      node.setAttribute('type', 'button');
    }
  });

  purifier = instance;
  return purifier;
}

/**
 * Link text that is only a citation marker (`1`, `[2]`, `†`) is rendered as a
 * superscript citation rather than inline prose.
 */
function isCitationMarker(text: string): boolean {
  return /^\s*\[?\s*(?:\d{1,3}|[†‡*])\s*\]?\s*$/.test(text);
}

/** Inline code up to this many characters is kept on one line. */
const INLINE_CODE_NOWRAP_MAX = 24;

function createRenderer(): Partial<Renderer> & ThisType<Renderer> {
  const defaults = new Renderer();
  return {
    // Raw HTML is never passed through: show it literally.
    html({ text, block }: Tokens.HTML | Tokens.Tag): string {
      const escaped = escapeHtml(text);
      return block ? `<p class="md-raw-html">${escaped}</p>` : escaped;
    },

    link({ href, title, tokens, text }: Tokens.Link): string {
      const inner = this.parser.parseInline(tokens);
      const classified = classifyHref(href);
      if (!classified) {
        const removed = escapeHtml(format(t`Link removed: unsupported URL`));
        return `<span class="md-link-unsafe" title="${removed}">${inner}</span>`;
      }
      if (classified.kind === 'fragment') {
        return `<a href="${escapeHtml(classified.href)}">${inner}</a>`;
      }
      const tooltip = title
        ? `${title} — ${classified.domain}`
        : `${classified.domain} — ${classified.href}`;
      const anchor = `<a href="${escapeHtml(classified.href)}" class="md-link" title="${escapeHtml(
        tooltip,
      )}" target="_blank" rel="noopener noreferrer nofollow">${inner}</a>`;
      return isCitationMarker(text) ? `<sup class="md-cite">${anchor}</sup>` : anchor;
    },

    image({ href, text }: Tokens.Image): string {
      const alt = text.trim();
      const src = safeHttpUrl(href);
      const badge = escapeHtml(imageLabel());
      const label = alt.length > 0 ? escapeHtml(alt) : badge;
      if (!src) {
        return `<span class="md-image md-image-unavailable" role="img" aria-label="${label}"><span class="md-image-badge">${badge}</span> ${label}</span>`;
      }
      const domain = displayDomain(new URL(src).hostname);
      const openTitle = escapeHtml(
        format(
          t({ comment: 'domain: the host the image is on' })`Open image externally — ${domain}`,
        ),
      );
      return (
        `<a class="md-image" href="${escapeHtml(src)}" target="_blank" rel="noopener noreferrer nofollow" ` +
        `title="${openTitle}">` +
        `<span class="md-image-badge">${badge}</span> <span class="md-image-alt">${label}</span> ` +
        `<span class="md-image-domain">${escapeHtml(domain)}</span></a>`
      );
    },

    // Inline code keeps an identifier whole (markdown.css `.md-code-token`):
    // a short token never wraps; a long one (a path, a long branch name) may
    // break after its path separators first, anywhere only as a last resort.
    codespan(token: Tokens.Codespan): string {
      const html = defaults.codespan.call(this, token);
      // Code reads left to right in a right to left document too.
      return token.text.length <= INLINE_CODE_NOWRAP_MAX
        ? html.replace('<code>', '<code dir="ltr" class="md-code-token">')
        : html
            .replace('<code>', '<code dir="ltr">')
            .replace(/([/\\])(?=[^<]*<\/code>)/g, '$1<wbr>');
    },

    code({ text, lang }: Tokens.Code): string {
      const language = (lang ?? '').trim().split(/\s+/)[0] ?? '';
      const safeLang = /^[\w+#.-]{1,40}$/.test(language) ? language : '';
      return (
        `<div class="md-code" data-md-code-lang="${escapeHtml(safeLang)}">` +
        `<div class="md-code-header"><span class="md-code-lang">${escapeHtml(safeLang || 'text')}</span>` +
        `<button type="button" class="md-code-copy" data-md-action="copy-code" aria-label="${escapeHtml(
          format(t`Copy code`),
        )}">${escapeHtml(copyLabel())}</button></div>` +
        `<div class="md-code-body" dir="ltr"><pre><code>${escapeHtml(text.replace(/\n$/, ''))}</code></pre></div></div>`
      );
    },

    table(token: Tokens.Table): string {
      // Wide tables scroll inside the turn instead of widening the page.
      return `<div class="md-table-wrap">${defaults.table.call(this, token)}</div>`;
    },
  };
}

/**
 * ChatGPT embeds opaque, provider-internal references in assistant text as
 * Private Use Area sequences: `U+E200 cite U+E202 turn0search3 U+E201` (and
 * similar `entity` / `filecite` forms). They carry no URL, render as tofu
 * boxes, and the real sources arrive as links or structured citations, so
 * they are removed together with the space before them.
 */
const PROVIDER_MARKER_RE = /[ \t]?\uE200[^\uE201\n]{0,500}\uE201/g;
const STRAY_MARKER_CHAR_RE = /[\uE200-\uE202]/g;

/** Remove provider-internal reference markers from transcript text. */
export function stripProviderMarkers(source: string): string {
  return source.replace(PROVIDER_MARKER_RE, '').replace(STRAY_MARKER_CHAR_RE, '');
}

/** Render plain text as paragraphs with preserved line breaks (no DOM available). */
function renderPlainText(source: string): string {
  return source
    .split(/\n{2,}/)
    .map(paragraph => `<p>${escapeHtml(paragraph).replace(/\n/g, '<br>')}</p>`)
    .join('');
}

/** The id prefix the cache renders with, replaced by each document's own. */
const CACHE_PREFIX = 'mdcachepfx7f3a';
/** The most recent documents (a feed remounts its rows as it scrolls). */
const cache = new Map<string, string>();
const CACHE_MAX = 400;

/**
 * Render untrusted GitHub-flavoured Markdown to sanitized HTML.
 *
 * Line breaks inside a paragraph are preserved (`breaks: true`), so plain
 * text such as a user prompt keeps its shape. When no DOM is available
 * (server-side rendering) the source is rendered as escaped plain text, which
 * is safe without a sanitizer.
 */
export function renderMarkdownToSafeHtml(
  source: string,
  options: RenderMarkdownOptions = {},
): string {
  const idPrefix = (options.idPrefix ?? 'md-').replace(/[^\w-]/g, '');
  const text = typeof source === 'string' ? source : '';
  const breaks = !options.reflow;
  const key = `${labelLocale()}\u0000${breaks ? text : `reflow:${text}`}`;
  // Without a sanitizer (server-side rendering): escaped plain text, uncached.
  if (!getPurifier()) return renderPlainText(stripProviderMarkers(text));
  let html = cache.get(key);
  if (html === undefined) {
    html = renderUncached(text, CACHE_PREFIX, breaks);
    if (cache.size >= CACHE_MAX) cache.delete(cache.keys().next().value!);
    cache.set(key, html);
  }
  return html.split(CACHE_PREFIX).join(idPrefix);
}

function renderUncached(source: string, idPrefix: string, breaks: boolean): string {
  const text = stripProviderMarkers(typeof source === 'string' ? source : '');
  const purify = getPurifier();
  if (!purify) return renderPlainText(text);

  const marked = new Marked({ gfm: true, breaks, async: false });
  marked.use(
    markedFootnote({
      prefixId: `${idPrefix}fn-`,
      description: escapeHtml(sourcesLabel()),
      sectionClass: 'md-footnotes',
      headingClass: 'md-footnotes-heading',
    }),
  );
  marked.use({ renderer: createRenderer() });

  let html: string;
  try {
    html = marked.parse(text) as string;
  } catch {
    return renderPlainText(text);
  }

  return purify.sanitize(html, {
    ALLOWED_TAGS,
    ALLOWED_ATTR,
    ALLOW_DATA_ATTR: true,
    ALLOW_ARIA_ATTR: false,
    // `id`s carry our per-document prefix, so they cannot clobber globals.
    SANITIZE_DOM: true,
  });
}

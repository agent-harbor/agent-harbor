/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Markdown helpers shared by the chat-history backfill normalizers.
 *
 * Every provider marks its citations differently (ChatGPT private-use
 * `cite` markers, Claude per-block character ranges, Grok `<grok:render>`
 * tags, Gemini grounding spans). The normalizers translate all of them into
 * one rendering, so stored turns read the same whatever their source:
 *
 * - an inline marker `[n]` after the supported text, written as a Markdown
 *   link to the source (`[\[n\]](url)`) when the source has a URL, and as
 *   escaped plain text (`\[n\]`) when it does not (an uploaded file);
 * - a `**Sources**` list closing the turn, one numbered entry per source;
 * - the same sources as structured {@link ChatCitation} records on the turn,
 *   so a UI can draw source chips without parsing the Markdown.
 *
 * The turn schema is specified in `specs/Encrypted-Chat-History-Database.md`
 * ("Conversation payload"). Markdown syntax follows GitHub-flavoured
 * Markdown: https://github.github.com/gfm/
 */

/** A source a turn cites. Field names are part of the stored turn schema. */
export interface ChatCitation {
  /** 1-based number of the `[n]` marker in the turn's Markdown. */
  index: number;
  /** Source URL (redirect wrappers removed), absent for uploaded files. */
  url?: string;
  /** Source title, or the file name for uploaded files. */
  title?: string;
  /** The span of the reply this source supports, when the provider says. */
  citedText?: string;
  /** `web` (default when absent), `file` (an uploaded file), or `post` (a social post). */
  kind?: 'web' | 'file' | 'post';
}

/** One normalized conversation turn as the backfill RPC returns it. */
export interface NormalizedTurn {
  role: 'user' | 'assistant' | 'system';
  /** GitHub-flavoured Markdown. */
  content: string;
  /** ISO 8601 time of the turn, when the provider reports one. */
  timestamp?: string;
  /** Provider message id. */
  turnId?: string;
  /** Model that produced an assistant turn, when the provider reports it. */
  model?: string;
  citations?: ChatCitation[];
}

/**
 * The provider's own conversation payload, kept verbatim so a better
 * rendering can be re-derived later without downloading the conversation
 * again.
 */
export interface ChatSourceCapture {
  /** `chatgpt`, `claude`, `grok` or `gemini`. */
  provider: string;
  /**
   * Names the endpoint and wrapper shape of {@link body}, e.g.
   * `chatgpt.backend-api.conversation/v1`. Bump the version when the wrapper
   * this code builds around the provider's JSON changes.
   */
  schema: string;
  /** When the payload was fetched (ISO 8601). */
  capturedAt: string;
  /** The payload as JSON text. */
  body: string;
}

/**
 * Remove link wrappers that hide the real target.
 *
 * - Google redirects (`https://www.google.com/url?q=<target>`), used by
 *   Gemini and by links copied out of Google products.
 * - Google searches for a bare URL (`https://www.google.com/search?q=<url>`),
 *   which Gemini emits for links it could not verify; the target is the URL.
 * - The `utm_source=chatgpt.com` tracking parameter ChatGPT appends to every
 *   cited URL.
 *
 * Anything that does not parse as an http(s) URL is returned unchanged.
 */
export function normalizeLinkUrl(raw: string): string {
  const trimmed = raw.trim();
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return trimmed;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return trimmed;

  if (/(^|\.)google\.[a-z.]+$/i.test(url.hostname)) {
    const target =
      url.pathname === '/url'
        ? (url.searchParams.get('q') ?? url.searchParams.get('url'))
        : url.pathname === '/search'
          ? url.searchParams.get('q')
          : null;
    if (target && /^https?:\/\/\S+$/i.test(target.trim())) {
      return normalizeLinkUrl(target);
    }
  }

  if (url.searchParams.get('utm_source') === 'chatgpt.com') {
    url.searchParams.delete('utm_source');
    // `URL.toString()` keeps a bare `?` when the last parameter is removed.
    return url.toString().replace(/\?(#|$)/, '$1');
  }
  return trimmed;
}

/** Escape text for use inside Markdown link text. */
export function escapeLinkText(text: string): string {
  return text
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/([\\[\]])/g, '\\$1');
}

/**
 * Format a link destination. Destinations with spaces or parentheses are
 * written in the `<…>` form, which needs no further escaping
 * (https://spec.commonmark.org/0.31.2/#link-destination).
 */
export function linkDestination(url: string): string {
  return /[\s()<>]/.test(url) ? `<${url.replace(/[<>]/g, encodeURIComponent)}>` : url;
}

/** `[text](url)` with the text escaped and the URL normalized. */
export function markdownLink(text: string, url: string): string {
  const target = normalizeLinkUrl(url);
  return `[${escapeLinkText(text) || escapeLinkText(target)}](${linkDestination(target)})`;
}

/** A single fence can never be closed by its content: use a longer run. */
export function fencedCodeBlock(code: string, language = ''): string {
  const longestRun = Math.max(2, ...(code.match(/`+/g) ?? []).map(run => run.length));
  const fence = '`'.repeat(longestRun + 1);
  const body = code.endsWith('\n') ? code : `${code}\n`;
  return `${fence}${language.trim()}\n${body}${fence}`;
}

/** Ranges `[start, end)` of fenced code blocks in `md` (open fences run to the end). */
export function fencedCodeRanges(md: string): Array<[number, number]> {
  const ranges: Array<[number, number]> = [];
  const fenceRe = /^ {0,3}(`{3,}|~{3,})[^\n]*$/gm;
  let open: { start: number; marker: string } | undefined;
  for (let m = fenceRe.exec(md); m; m = fenceRe.exec(md)) {
    const marker = m[1];
    if (!open) {
      open = { start: m.index, marker };
    } else if (marker[0] === open.marker[0] && marker.length >= open.marker.length) {
      ranges.push([open.start, m.index + m[0].length]);
      open = undefined;
    }
  }
  if (open) ranges.push([open.start, md.length]);
  return ranges;
}

/**
 * Rewrite every inline link target in `md` through {@link normalizeLinkUrl},
 * leaving fenced code untouched.
 */
export function normalizeMarkdownLinks(md: string): string {
  // `](` + an http(s) URL that may contain balanced parentheses (Wikipedia).
  const linkRe = /\]\((<)?(https?:\/\/(?:[^\s()<>]|\([^\s()<>]*\))+)(>)?((?:\s+"[^"]*")?)\)/g;
  const rewrite = (segment: string) =>
    segment.replace(linkRe, (whole, _lt, url: string, _gt, title: string) => {
      const target = normalizeLinkUrl(url);
      return target === url ? whole : `](${linkDestination(target)}${title})`;
    });
  let out = '';
  let cursor = 0;
  for (const [start, end] of fencedCodeRanges(md)) {
    out += rewrite(md.slice(cursor, start)) + md.slice(start, end);
    cursor = end;
  }
  return out + rewrite(md.slice(cursor));
}

/**
 * Move an insertion point so a citation marker never lands inside fenced
 * code or in the middle of a word: past the end of a code block, and forward
 * to the end of the current word.
 */
export function safeInsertionPoint(md: string, pos: number): number {
  let p = Math.max(0, Math.min(pos, md.length));
  for (const [start, end] of fencedCodeRanges(md)) {
    if (p > start && p < end) {
      p = end;
      break;
    }
  }
  while (p > 0 && p < md.length && /\w/.test(md[p - 1]) && /\w/.test(md[p])) p++;
  return p;
}

/** Insert strings at positions of `text` (positions refer to the original text). */
export function insertAt(text: string, inserts: Array<{ pos: number; str: string }>): string {
  const sorted = [...inserts].sort((a, b) => a.pos - b.pos);
  let out = '';
  let cursor = 0;
  for (const { pos, str } of sorted) {
    const p = Math.max(cursor, Math.min(pos, text.length));
    out += text.slice(cursor, p) + str;
    cursor = p;
  }
  return out + text.slice(cursor);
}

/**
 * Find where a cited span sits in `text`.
 *
 * Providers report offsets that drift from the Markdown they return (Gemini's
 * count the rendered text, not the Markdown source), so the span is searched
 * for, preferring the occurrence nearest the reported offset.
 *
 * @returns the end of the located span, or `undefined` when it is not found
 */
export function locateSpanEnd(text: string, span: string, hint?: number): number | undefined {
  const needle = span.trim();
  if (!needle) return undefined;
  const hits: number[] = [];
  for (let i = text.indexOf(needle); i >= 0; i = text.indexOf(needle, i + 1)) hits.push(i);
  if (hits.length === 0) return undefined;
  const target = hint ?? 0;
  const best = hits.reduce((a, b) => (Math.abs(b - target) < Math.abs(a - target) ? b : a));
  return best + needle.length;
}

/**
 * Collects the sources one turn cites, numbers them in order of first use,
 * and renders their markers and the closing sources list.
 */
export class CitationCollector {
  private readonly items: ChatCitation[] = [];
  private readonly byKey = new Map<string, ChatCitation>();

  /**
   * Register a source (deduplicated by URL, or by kind and title when there
   * is no URL) and return its number.
   */
  add(source: Omit<ChatCitation, 'index'>): number {
    const url = source.url ? normalizeLinkUrl(source.url) : undefined;
    const title = source.title?.replace(/\s+/g, ' ').trim() || undefined;
    const key = url ? `u:${url}` : `t:${source.kind ?? 'web'}:${title ?? ''}`;
    const existing = this.byKey.get(key);
    if (existing) {
      if (!existing.title && title) existing.title = title;
      if (!existing.citedText && source.citedText) existing.citedText = source.citedText;
      return existing.index;
    }
    const citation: ChatCitation = { index: this.items.length + 1 };
    if (url) citation.url = url;
    if (title) citation.title = title;
    if (source.citedText) citation.citedText = source.citedText;
    if (source.kind && source.kind !== 'web') citation.kind = source.kind;
    this.items.push(citation);
    this.byKey.set(key, citation);
    return citation.index;
  }

  /** Inline markers for sources `indices`, in the given order, without repeats. */
  markers(indices: number[]): string {
    return [...new Set(indices)]
      .map(i => this.items[i - 1])
      .filter((c): c is ChatCitation => c !== undefined)
      .map(c => (c.url ? `[\\[${c.index}\\]](${linkDestination(c.url)})` : `\\[${c.index}\\]`))
      .join('');
  }

  get citations(): ChatCitation[] {
    return this.items.map(c => ({ ...c }));
  }

  get size(): number {
    return this.items.length;
  }

  /** The closing `**Sources**` list, or an empty string when nothing is cited. */
  sourcesMarkdown(): string {
    if (this.items.length === 0) return '';
    const lines = this.items.map(c => {
      const label = c.title || c.url || 'Source';
      const body = c.url ? markdownLink(label, c.url) : escapeLinkText(label);
      return `${c.index}. ${c.kind === 'file' ? `File: ${body}` : body}`;
    });
    return `**Sources**\n\n${lines.join('\n')}`;
  }

  /** `content` followed by the sources list (if any). */
  finish(content: string): string {
    const sources = this.sourcesMarkdown();
    const body = content.trim();
    return sources ? `${body}\n\n${sources}` : body;
  }
}

/** A turn's `citations`, omitted when empty so stored payloads stay small. */
export function citationsField(collector: CitationCollector): { citations?: ChatCitation[] } {
  return collector.size > 0 ? { citations: collector.citations } : {};
}

/** Infer a fence language from a file name (`build.js` → `js`). */
export function languageForFileName(name: string | undefined): string {
  const ext = /\.([A-Za-z0-9+#-]+)$/.exec(name ?? '')?.[1]?.toLowerCase() ?? '';
  return ext === 'md' || ext === 'txt' || ext === 'markdown' ? '' : ext;
}

/** True for a file the UI shows as a document rather than code. */
export function isDocumentFileName(name: string | undefined, mime?: string): boolean {
  if (mime && /markdown|text\/plain/i.test(mime)) return true;
  return !name || /\.(md|markdown|txt)$/i.test(name) || !/\.[A-Za-z0-9]+$/.test(name);
}

/** Byte count of a string, for size reports. */
export function utf8Length(text: string): number {
  return Buffer.byteLength(text, 'utf8');
}

/** `## User` / `## Assistant` sections, the whole-conversation Markdown export. */
export function formatTurnsMarkdown(
  turns: ReadonlyArray<Pick<NormalizedTurn, 'role' | 'content'>>,
): string {
  return turns
    .filter(t => t.content.trim().length > 0)
    .map(t => {
      const who = t.role === 'user' ? 'User' : t.role === 'assistant' ? 'Assistant' : 'System';
      return `## ${who}\n\n${t.content.trim()}`;
    })
    .join('\n\n');
}

/** Human-readable size, for attachment lines. */
export function formatByteSize(bytes: number | undefined): string {
  if (bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return '';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * One line naming an uploaded file. File contents are not inlined (they can
 * be megabytes); the raw source capture keeps whatever the provider returned.
 */
export function attachmentLine(name: string, details: Array<string | undefined> = []): string {
  const extra = details.filter((d): d is string => Boolean(d && d.trim())).join(', ');
  return `*Attachment: ${escapeLinkText(name || 'unnamed file')}${extra ? ` (${extra})` : ''}*`;
}

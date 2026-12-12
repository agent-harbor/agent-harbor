/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Markdown -- renders untrusted GitHub-flavoured Markdown safely.
 *
 * The HTML comes from `renderMarkdownToSafeHtml` (marked + DOMPurify, no raw
 * HTML, no images, safe links only). After it is inserted this component
 * progressively enhances it:
 *
 * - fenced code blocks are syntax-highlighted with Shiki. The highlighter is
 *   requested through a dynamic `import()` only when a document contains a
 *   fenced block with a language, so a bundle that does not already include
 *   Shiki for other components does not pay for it up front;
 * - code-block "Copy" buttons copy the block's text;
 * - `#fragment` links (footnote references and back-references) scroll inside
 *   this document instead of letting the router navigate.
 */

import { createEffect, createMemo, createUniqueId, onCleanup, type JSX } from 'solid-js';
import createDOMPurify from 'dompurify';

import { copyLabel, renderMarkdownToSafeHtml } from './render-markdown.js';
import { format, t } from '../../l10n';
import { scrollIntoView } from '../../lib/motion.js';

export interface MarkdownProps {
  /** Markdown source. Treated as untrusted. */
  source: string;
  /** Extension classes for the container. */
  class?: string;
  /** Reflow hard-wrapped paragraphs (a single line break is a space); default false. */
  reflow?: boolean;
  /** Test id for the container (defaults to `markdown`). */
  testId?: string;
}

/** Languages that are not worth loading the highlighter for. */
const PLAIN_LANGUAGES = new Set(['', 'text', 'plain', 'plaintext', 'txt', 'output', 'console']);

/**
 * Sanitize Shiki's output before inserting it. Shiki escapes the code it
 * highlights, so this is defence in depth; inline `style` is kept because the
 * theme's syntax colours are carried as CSS custom properties.
 */
function sanitizeHighlighted(html: string): string | null {
  if (typeof window === 'undefined') return null;
  return createDOMPurify(window).sanitize(html, {
    ALLOWED_TAGS: ['pre', 'code', 'span'],
    ALLOWED_ATTR: ['class', 'style'],
  });
}

async function highlightCodeBlocks(root: HTMLElement, isCurrent: () => boolean): Promise<void> {
  const blocks = Array.from(root.querySelectorAll<HTMLElement>('.md-code')).filter(
    block => !PLAIN_LANGUAGES.has((block.dataset['mdCodeLang'] ?? '').toLowerCase()),
  );
  if (blocks.length === 0) return;

  let highlightCode: (code: string, language?: string) => Promise<string>;
  try {
    ({ highlightCode } = await import('../../lib/syntax-highlighter.js'));
  } catch {
    return; // Highlighting is progressive enhancement; plain code stays.
  }

  for (const block of blocks) {
    if (!isCurrent()) return;
    const body = block.querySelector<HTMLElement>('.md-code-body');
    const code = body?.querySelector('code');
    if (!body || !code) continue;
    try {
      const html = await highlightCode(code.textContent ?? '', block.dataset['mdCodeLang']);
      if (!isCurrent() || !html.includes('<pre')) continue;
      const safe = sanitizeHighlighted(html);
      if (safe) body.innerHTML = safe;
    } catch {
      // Keep the unhighlighted block.
    }
  }
}

function copyCode(button: HTMLElement): void {
  const text = button.closest('.md-code')?.querySelector('code')?.textContent ?? '';
  if (typeof navigator === 'undefined' || !navigator.clipboard) return;
  void navigator.clipboard.writeText(text).then(
    () => {
      button.textContent = format(t`Copied`);
      setTimeout(() => {
        button.textContent = copyLabel();
      }, 1500);
    },
    () => {
      button.textContent = format(t`Copy failed`);
    },
  );
}

function scrollToFragment(root: HTMLElement, href: string): void {
  const id = href.slice(1);
  if (!id) return;
  const escaped = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(id) : id;
  const target = root.querySelector<HTMLElement>(`#${escaped}`);
  scrollIntoView(target, { block: 'nearest' });
}

/**
 * Render untrusted Markdown. Safe for chat transcripts and LLM output.
 */
export function Markdown(props: MarkdownProps): JSX.Element {
  // Footnote ids must be unique per document on a page with many turns.
  const idPrefix = `md${createUniqueId()}-`.replace(/[^\w-]/g, '');
  const html = createMemo(() =>
    renderMarkdownToSafeHtml(props.source, { idPrefix, reflow: props.reflow ?? false }),
  );
  let container: HTMLDivElement | undefined;
  let generation = 0;

  createEffect(() => {
    html(); // re-run after every content change (innerHTML is applied first)
    const current = ++generation;
    if (container) void highlightCodeBlocks(container, () => current === generation);
  });
  onCleanup(() => {
    generation += 1;
  });

  const handleClick = (event: MouseEvent) => {
    const target = event.target as Element | null;
    if (!container || !target?.closest) return;

    const action = target.closest<HTMLElement>('[data-md-action]');
    if (action && container.contains(action)) {
      event.preventDefault();
      if (action.dataset['mdAction'] === 'copy-code') copyCode(action);
      return;
    }

    const anchor = target.closest<HTMLAnchorElement>('a[href]');
    if (anchor && container.contains(anchor)) {
      const href = anchor.getAttribute('href') ?? '';
      if (href.startsWith('#')) {
        event.preventDefault();
        scrollToFragment(container, href);
      }
      // External links carry target="_blank" + rel=noopener, which the router
      // ignores; in the desktop shell new windows are denied, so the app
      // window itself is never navigated.
    }
  };

  return (
    <div
      ref={el => {
        container = el;
      }}
      class={`ah-markdown ${props.class ?? ''}`}
      data-testid={props.testId ?? 'markdown'}
      onClick={handleClick}
      // Sanitized by renderMarkdownToSafeHtml (marked with HTML disabled + DOMPurify allowlist)
      innerHTML={html()}
    />
  );
}

export default Markdown;

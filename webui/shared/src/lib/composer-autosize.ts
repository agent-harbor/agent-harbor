/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Composers wrap and grow upwards (specs/Design-System/Design-System.md,
 * `ds-composer-grow`; the operator, 2026-12-08: "In all of our UIs, entering
 * a long line should wrap and make the composer grow upwards"):
 *
 * - the box wraps (at a word, or inside a word wider than the box) and never
 *   scrolls sideways; the wrap is display only, so the value holds no newline
 *   the user did not type;
 * - it is one line tall when empty and grows by whole lines, up to a cap of
 *   40% of the viewport's height (never fewer than three lines), past which
 *   it scrolls inside itself with the caret's line in view;
 * - it shrinks by the same rule, so a send (an empty value) returns it to one
 *   line; each step is immediate (no height transition);
 * - its bottom edge stays put: a docked host (the task page's composer under
 *   the feed) does that by its layout, and in a scrolling host the scroller
 *   moves by what the box grew (`keepBottom`), so the content above gives way.
 *
 * The one implementation for every WebUI composer, through
 * `components/common/ComposerTextarea`. Framework-free.
 */

/** The cap: this share of the viewport's height. */
export const COMPOSER_CAP_SHARE = 0.4;
/** The cap is never fewer lines than this. */
export const COMPOSER_CAP_MIN_LINES = 3;

/** A composer's measurements, in px. */
export interface ComposerBox {
  /** The text's natural height: its wrapped lines plus the vertical padding (a scrollHeight). */
  content: number;
  /** One line's height. */
  line: number;
  /** The vertical padding, top and bottom. */
  padding: number;
  /** The vertical border, top and bottom. */
  border: number;
  /** The viewport's height. */
  viewport: number;
}

export interface ComposerSize {
  /** The box's border-box height, in px: whole lines plus padding and border. */
  height: number;
  /** The text is taller than the cap: the box scrolls inside itself. */
  scrolls: boolean;
  /** The lines the text takes, wrapped. */
  lines: number;
}

/** The size of a composer for its text (pure: the rule's arithmetic). */
export function composerSize(box: ComposerBox): ComposerSize {
  const line = box.line > 0 ? box.line : 16;
  // A sub-pixel line height leaves a fraction over: it is not another line.
  const lines = Math.max(1, Math.ceil((box.content - box.padding) / line - 0.05));
  const capLines = Math.max(
    COMPOSER_CAP_MIN_LINES,
    Math.floor((box.viewport * COMPOSER_CAP_SHARE - box.padding - box.border) / line),
  );
  const shown = Math.min(lines, capLines);
  return { height: shown * line + box.padding + box.border, scrolls: lines > capLines, lines };
}

/** What the measuring copy takes from the composer, so it wraps the same. */
const MIRRORED = [
  'box-sizing',
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'font-variant',
  'font-stretch',
  'font-feature-settings',
  'letter-spacing',
  'word-spacing',
  'text-transform',
  'text-indent',
  'line-height',
  'padding-top',
  'padding-bottom',
  'padding-left',
  'padding-right',
  'border-top-width',
  'border-bottom-width',
  'border-left-width',
  'border-right-width',
  'border-top-style',
  'border-bottom-style',
  'border-left-style',
  'border-right-style',
  'white-space',
  'overflow-wrap',
  'word-break',
  'tab-size',
  'direction',
] as const;

/**
 * One hidden copy per document measures the text, so the composer itself
 * never collapses to measure: a collapse would move what is around it and
 * clamp the scroll of the feed above it.
 */
const probes = new WeakMap<Document, HTMLTextAreaElement>();
function probeFor(doc: Document): HTMLTextAreaElement {
  let probe = probes.get(doc);
  if (!probe || !probe.isConnected) {
    probe = doc.createElement('textarea');
    probe.setAttribute('aria-hidden', 'true');
    probe.tabIndex = -1;
    probe.disabled = true;
    probe.rows = 1;
    probe.dataset['composerProbe'] = '';
    const s = probe.style;
    s.position = 'absolute';
    s.top = '0';
    s.left = '-10000px';
    s.visibility = 'hidden';
    s.pointerEvents = 'none';
    s.height = '0';
    s.minHeight = '0';
    s.maxHeight = 'none';
    s.overflow = 'hidden';
    s.resize = 'none';
    doc.body.appendChild(probe);
    probes.set(doc, probe);
  }
  return probe;
}

const px = (value: string): number => Number.parseFloat(value) || 0;

/** The element that scrolls `el` vertically, if one does. */
function scrollParent(el: HTMLElement): HTMLElement | null {
  const doc = el.ownerDocument;
  const view = doc.defaultView;
  for (let node = el.parentElement; node; node = node.parentElement) {
    if (node === doc.body || node === doc.documentElement) break;
    const overflow = view?.getComputedStyle(node).overflowY ?? '';
    if ((overflow === 'auto' || overflow === 'scroll') && node.scrollHeight > node.clientHeight)
      return node;
  }
  const page = doc.scrollingElement as HTMLElement | null;
  return page && page.scrollHeight > page.clientHeight ? page : null;
}

export interface FitComposerOptions {
  /**
   * In a scrolling host, the box's bottom edge stays where it was on screen
   * while the user types: the scroller moves by what the box grew or shrank.
   * Default true. The home page's inline draft card turns it off.
   */
  keepBottom?: boolean;
}

/**
 * Sizes a composer's textarea to its text by the rule. Call it on every
 * change of the text, the box's width, or the viewport's height. A box not
 * laid out (hidden) is left as it is.
 */
export function fitComposer(el: HTMLTextAreaElement, options: FitComposerOptions = {}): void {
  const doc = el.ownerDocument;
  const view = doc.defaultView;
  if (!view || !doc.body) return;
  const width = el.getBoundingClientRect().width;
  if (width <= 0) return;
  const style = view.getComputedStyle(el);

  const probe = probeFor(doc);
  for (const name of MIRRORED) probe.style.setProperty(name, style.getPropertyValue(name));
  probe.style.width = `${width}px`;
  // A box that scrolls has a scrollbar: its copy wraps to the same width.
  probe.style.overflowY = el.style.overflowY === 'auto' ? 'scroll' : 'hidden';
  probe.value = el.value;

  const padding = px(style.paddingTop) + px(style.paddingBottom);
  const border = px(style.borderTopWidth) + px(style.borderBottomWidth);
  const line = px(style.lineHeight) || px(style.fontSize) * 1.2 || 16;
  const size = composerSize({
    content: probe.scrollHeight,
    line,
    padding,
    border,
    viewport: view.innerHeight,
  });

  const height = `${size.height}px`;
  const overflowY = size.scrolls ? 'auto' : 'hidden';
  if (el.style.height === height && el.style.overflowY === overflowY) return;

  const typing = options.keepBottom !== false && doc.activeElement === el;
  const before = typing ? el.getBoundingClientRect().bottom : 0;
  el.style.height = height;
  el.style.overflowY = overflowY;
  // Past the cap, the caret's line stays in view: typing at the end follows it.
  if (size.scrolls && (el.selectionEnd ?? el.value.length) >= el.value.length)
    el.scrollTop = el.scrollHeight;
  if (typing) {
    const moved = el.getBoundingClientRect().bottom - before;
    if (Math.abs(moved) >= 0.5) {
      const scroller = scrollParent(el);
      if (scroller) scroller.scrollTop += moved;
    }
  }
}

/**
 * Keeps a composer fitted: on its input, a change of its width, a resize of
 * the window and the web fonts' arrival. Returns the detach. The host also
 * calls `fitComposer` when it sets the value itself (a send clears it).
 */
export function attachComposerAutosize(
  el: HTMLTextAreaElement,
  options: FitComposerOptions = {},
): () => void {
  const view = el.ownerDocument.defaultView;
  const fit = () => fitComposer(el, options);
  el.addEventListener('input', fit);
  view?.addEventListener('resize', fit);
  let width = -1;
  const observer =
    typeof ResizeObserver === 'undefined'
      ? null
      : new ResizeObserver(entries => {
          const next = entries[entries.length - 1]?.contentRect.width ?? 0;
          // The box's own growth changes its height only: refit on width.
          if (next === width) return;
          width = next;
          fit();
        });
  observer?.observe(el);
  let live = true;
  void el.ownerDocument.fonts?.ready.then(() => {
    if (live) fit();
  });
  fit();
  return () => {
    live = false;
    el.removeEventListener('input', fit);
    view?.removeEventListener('resize', fit);
    observer?.disconnect();
  };
}

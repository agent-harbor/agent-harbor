/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Range comments: select text inside the wrapped content (an AREQ, a diff) and
 * a small "Comment" button appears by the selection; it opens a popover whose
 * comment the caller sends to the Manager as an operator turn.
 *
 * The wrapper knows nothing about AREQs or diffs: `describe` turns the DOM
 * range into what the caller needs (the AREQ field, the file and lines), and
 * returns `null` for a selection that should not be commented on.
 */

import { For, Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

export interface SelectedRange<T> {
  /** The selected text. */
  quote: string;
  /** What `describe` said about where the selection is. */
  where: T;
}

export interface SelectionCommentProps<T> {
  children: JSX.Element;
  describe: (range: Range, root: HTMLElement) => T | null;
  onSend: (selection: SelectedRange<T>, comment: string) => Promise<void>;
  /** Names the destination in the popover, e.g. "the conversation it came from". */
  destination?: string;
  /** Opens the popover at once on this selection (Storybook, tests). */
  initial?: SelectedRange<T> & { comment?: string };
  class?: string;
  testId?: string;
}

/** Where the selection is on screen: its box and its line boxes (for the highlight). */
interface Anchor {
  left: number;
  right: number;
  top: number;
  bottom: number;
  rects: { left: number; top: number; width: number; height: number }[];
}

const POPOVER_WIDTH = 320;
/** About the popover's height, to choose below or above the selection. */
const POPOVER_HEIGHT = 180;
const GAP = 6;

function clampX(x: number, width: number): number {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1024;
  return Math.max(8, Math.min(x, vw - width - 8));
}

/** The nearest ancestor that clips its overflow (a diff hunk's scroller), if any. */
function clipBoxOf(node: Node, root: HTMLElement): DOMRect | undefined {
  for (
    let el: Element | null = node instanceof Element ? node : node.parentElement;
    el && el !== root.parentElement;
    el = el.parentElement
  ) {
    const style = getComputedStyle(el);
    if (style.overflowX !== 'visible' || style.overflowY !== 'visible')
      return el.getBoundingClientRect();
  }
  return undefined;
}

/**
 * The highlight's boxes: one per line (the line's token boxes unioned, so no
 * overlaps or gaps), clipped to the scroller the selection sits in, so it
 * never runs past a hunk's edge.
 */
function lineBoxes(range: Range, root: HTMLElement): Anchor['rects'] {
  const lines: { left: number; right: number; top: number; bottom: number }[] = [];
  for (const r of Array.from(range.getClientRects())) {
    if (r.width <= 0 || r.height <= 0) continue;
    const mid = (r.top + r.bottom) / 2;
    const line = lines.find(l => mid > l.top && mid < l.bottom);
    if (line) {
      line.left = Math.min(line.left, r.left);
      line.right = Math.max(line.right, r.right);
      line.top = Math.min(line.top, r.top);
      line.bottom = Math.max(line.bottom, r.bottom);
    } else lines.push({ left: r.left, right: r.right, top: r.top, bottom: r.bottom });
  }
  const clip = clipBoxOf(range.commonAncestorContainer, root);
  return lines
    .map(l =>
      clip
        ? {
            left: Math.max(l.left, clip.left),
            right: Math.min(l.right, clip.right),
            top: Math.max(l.top, clip.top),
            bottom: Math.min(l.bottom, clip.bottom),
          }
        : l,
    )
    .filter(l => l.right > l.left && l.bottom > l.top)
    .map(l => ({ left: l.left, top: l.top, width: l.right - l.left, height: l.bottom - l.top }));
}

function anchorOf(range: Range, fallback: HTMLElement): Anchor {
  // jsdom has no layout: fall back to the wrapper's own box.
  const box =
    typeof range.getBoundingClientRect === 'function'
      ? range.getBoundingClientRect()
      : fallback.getBoundingClientRect();
  const rects = typeof range.getClientRects === 'function' ? lineBoxes(range, fallback) : [];
  return { left: box.left, right: box.right, top: box.top, bottom: box.bottom, rects };
}

/** A DOM range over the first occurrence of `quote` in `root`'s text (the stories' preset selection). */
function rangeOfText(root: HTMLElement, quote: string): Range | null {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  let text = '';
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    nodes.push(n as Text);
    text += (n as Text).data;
  }
  const at = text.indexOf(quote);
  if (at < 0) return null;
  const range = document.createRange();
  let offset = 0;
  let started = false;
  for (const node of nodes) {
    const end = offset + node.data.length;
    if (!started && at < end) {
      range.setStart(node, at - offset);
      started = true;
    }
    if (started && at + quote.length <= end) {
      range.setEnd(node, at + quote.length - offset);
      return range;
    }
    offset = end;
  }
  return null;
}

export function SelectionComment<T>(props: SelectionCommentProps<T>): JSX.Element {
  let root: HTMLDivElement | undefined;
  // `code`: the selection is in a diff's code, so its quote is shown in mono.
  const [pending, setPending] = createSignal<
    (SelectedRange<T> & { at: Anchor; code: boolean }) | undefined
  >();
  const [open, setOpen] = createSignal(false);
  const [comment, setComment] = createSignal('');
  const [sending, setSending] = createSignal(false);
  const [failure, setFailure] = createSignal<string | undefined>();
  const [sent, setSent] = createSignal(false);

  function readSelection(): void {
    if (open() || !root) return;
    const selection = typeof window !== 'undefined' ? window.getSelection() : null;
    if (!selection || selection.isCollapsed || selection.rangeCount === 0) {
      setPending(undefined);
      return;
    }
    const range = selection.getRangeAt(0);
    if (!root.contains(range.startContainer) || !root.contains(range.endContainer)) {
      setPending(undefined);
      return;
    }
    const quote = selection.toString().trim();
    const where = quote ? props.describe(range, root) : null;
    if (!quote || where === null) {
      setPending(undefined);
      return;
    }
    setPending({ quote, where, at: anchorOf(range, root), code: inCode(range) });
  }

  // After the browser has updated the selection for this mouse-up or key-up.
  const later = () => setTimeout(readSelection, 0);

  function openPopover(): void {
    setComment('');
    setFailure(undefined);
    setSent(false);
    setOpen(true);
  }

  function close(): void {
    setOpen(false);
    setPending(undefined);
    setComment('');
    setFailure(undefined);
  }

  async function send(): Promise<void> {
    const selection = pending();
    const text = comment().trim();
    if (!selection || !text) return;
    setSending(true);
    setFailure(undefined);
    try {
      await props.onSend({ quote: selection.quote, where: selection.where }, text);
      setSent(true);
      setTimeout(close, 1200);
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
    } finally {
      setSending(false);
    }
  }

  onMount(() => {
    const onSelectionChange = () => {
      if (open()) return;
      const selection = window.getSelection();
      if (!selection || selection.isCollapsed) setPending(undefined);
    };
    document.addEventListener('selectionchange', onSelectionChange);
    onCleanup(() => document.removeEventListener('selectionchange', onSelectionChange));
    const initial = props.initial;
    if (initial && root) {
      const wrapper = root;
      // The preset selection is anchored to its text once the content has
      // rendered (a diff highlights and loads asynchronously).
      let tries = 0;
      const place = () => {
        const range = rangeOfText(wrapper, initial.quote);
        if (!range && ++tries < 30) {
          timer = setTimeout(place, 100);
          return;
        }
        setPending({
          quote: initial.quote,
          where: initial.where,
          at: range ? anchorOf(range, wrapper) : anchorOf(document.createRange(), wrapper),
          code: !!range && inCode(range),
        });
        setOpen(true);
        setComment(initial.comment ?? '');
        // Measure again once the web fonts have settled the text's layout.
        void document.fonts?.ready.then(() => {
          const settled = rangeOfText(wrapper, initial.quote);
          if (settled) setPending(prev => prev && { ...prev, at: anchorOf(settled, wrapper) });
        });
      };
      let timer = setTimeout(place, 0);
      onCleanup(() => clearTimeout(timer));
    }
  });

  /** Below the selection, or above it when there is no room below (RSB-22); never over it. */
  const popoverPlacement = (at: Anchor): JSX.CSSProperties => {
    const vh = typeof window !== 'undefined' ? window.innerHeight : 768;
    const left = `${clampX(at.left, POPOVER_WIDTH)}px`;
    const width = `${POPOVER_WIDTH}px`;
    if (at.bottom + GAP + POPOVER_HEIGHT > vh - 8 && at.top - GAP - POPOVER_HEIGHT >= 8) {
      return { left, width, bottom: `${vh - at.top + GAP}px` };
    }
    return { left, width, top: `${at.bottom + GAP}px` };
  };

  return (
    <div
      ref={root}
      class={props.class}
      data-testid={props.testId}
      onMouseUp={later}
      onKeyUp={later}
    >
      {props.children}
      <Show when={pending()}>
        {p => (
          <Portal>
            {/* The selected range stays marked while the popover holds the focus (RSB-41). */}
            <Show when={open()}>
              <For each={p().at.rects}>
                {r => (
                  <div
                    class="pointer-events-none fixed z-40 rounded-sm bg-brand/25"
                    style={{
                      left: `${r.left}px`,
                      top: `${r.top}px`,
                      width: `${r.width}px`,
                      height: `${r.height}px`,
                    }}
                    data-testid="selection-comment-highlight"
                  />
                )}
              </For>
            </Show>
            <Show
              when={open()}
              fallback={
                <button
                  type="button"
                  class="btn btn-primary btn-sm fixed z-50 shadow-lg shadow-black/30"
                  style={{
                    left: `${clampX(p().at.right - 40, 90)}px`,
                    top: `${p().at.bottom + 4}px`,
                  }}
                  data-testid="selection-comment-button"
                  // Keep the selection: a mouse-down on a button would clear it first.
                  onMouseDown={e => e.preventDefault()}
                  onClick={openPopover}
                >
                  + Comment
                </button>
              }
            >
              <div
                class="popup-surface fixed z-50 p-2.5 text-xs"
                style={popoverPlacement(p().at)}
                role="dialog"
                aria-label="Comment on the selection"
                data-testid="selection-comment-popover"
              >
                <CommentComposer
                  quote={p().quote}
                  code={p().code}
                  destination={props.destination}
                  value={comment()}
                  onInput={setComment}
                  sending={sending()}
                  sent={sent()}
                  error={failure()}
                  onCancel={close}
                  onSend={() => void send()}
                  testId={part => `selection-comment-${part}`}
                />
              </div>
            </Show>
          </Portal>
        )}
      </Show>
    </div>
  );
}

export interface CommentComposerProps {
  /** The selected text, or null for a comment on the whole item. */
  quote: string | null;
  /** What a null quote is about, e.g. "the whole AREQ". */
  whole?: string;
  /** The quote is code (a diff selection): set in mono, as the selected text. */
  code?: boolean;
  /** Where the comment goes, e.g. "in the conversation it came from". */
  destination?: string | undefined;
  value: string;
  onInput: (value: string) => void;
  sending: boolean;
  sent: boolean;
  error?: string | undefined;
  onCancel: () => void;
  onSend: () => void;
  testId: (part: 'input' | 'send' | 'sent') => string;
}

/**
 * The one comment composer (RSB-22/23): the range popover's and the AREQ
 * card's docked one. The quote in a left-ruled block (<= 3 lines), a 3-row
 * textarea, the destination on its own line (it wraps, never truncated), then
 * Cancel and Send; "Sent to the Manager." in the success tone once sent.
 * Escape cancels, Ctrl/⌘+Enter sends.
 */
export function CommentComposer(props: CommentComposerProps): JSX.Element {
  return (
    <>
      <blockquote
        class="mb-2 line-clamp-3 border-l-2 border-brand/60 pl-2 text-secondary"
        classList={{ 'font-mono whitespace-pre-wrap': !!props.quote && !!props.code }}
      >
        {props.quote ?? (
          <span class="italic text-muted">Regarding {props.whole ?? 'all of it'}</span>
        )}
      </blockquote>
      <Show
        when={!props.sent}
        fallback={
          <p
            class="py-2 text-[color-mix(in_oklab,var(--status-success)_62%,var(--text-primary))]"
            data-testid={props.testId('sent')}
          >
            Sent to the Manager.
          </p>
        }
      >
        <textarea
          ref={el => setTimeout(() => el.focus(), 0)}
          class="w-full resize-y rounded border border-bdr-interactive bg-surface-input p-1.5 text-xs text-heading focus:border-brand focus:outline-none"
          rows={3}
          placeholder="Your comment for the Manager…"
          aria-label="Comment for the Manager"
          value={props.value}
          data-testid={props.testId('input')}
          onInput={e => props.onInput(e.currentTarget.value)}
          onKeyDown={e => {
            if (e.key === 'Escape') {
              e.preventDefault();
              props.onCancel();
            } else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
              e.preventDefault();
              props.onSend();
            }
          }}
        />
        <Show when={props.error}>
          {message => <p class="mt-1 text-status-error-text">{message()}</p>}
        </Show>
        <p class="mt-1 text-[11px] text-muted">
          To the Manager{props.destination ? `, ${props.destination}` : ''}
        </p>
        <div class="mt-2 flex items-center justify-end gap-2">
          <button
            type="button"
            class="btn btn-secondary btn-sm h-7"
            onClick={() => props.onCancel()}
          >
            Cancel
          </button>
          <button
            type="button"
            class="btn btn-primary btn-sm h-7"
            disabled={props.sending || props.value.trim() === ''}
            data-testid={props.testId('send')}
            onClick={() => props.onSend()}
          >
            {props.sending ? 'Sending…' : 'Send'}
          </button>
        </div>
      </Show>
    </>
  );
}

/** Whether the range starts in a diff's code (a DiffViewer row). */
function inCode(range: Range): boolean {
  return diffLineOf(range.startContainer) !== undefined;
}

/** The diff line number of the row holding `node` (DiffViewer's `data-line`), if any. */
export function diffLineOf(node: Node): number | undefined {
  const el = node instanceof Element ? node : node.parentElement;
  const row = el?.closest('[role="row"]');
  const n = Number.parseInt(row?.getAttribute('data-line') ?? '', 10);
  return Number.isFinite(n) ? n : undefined;
}

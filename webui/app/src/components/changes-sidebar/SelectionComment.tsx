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

import { Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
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

interface Anchor {
  x: number;
  y: number;
}

const POPOVER_WIDTH = 320;

function clampX(x: number, width: number): number {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1024;
  return Math.max(8, Math.min(x, vw - width - 8));
}

export function SelectionComment<T>(props: SelectionCommentProps<T>): JSX.Element {
  let root: HTMLDivElement | undefined;
  const [pending, setPending] = createSignal<(SelectedRange<T> & { at: Anchor }) | undefined>();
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
    // jsdom has no layout: fall back to the wrapper's own box.
    const rect =
      typeof range.getBoundingClientRect === 'function'
        ? range.getBoundingClientRect()
        : root.getBoundingClientRect();
    setPending({ quote, where, at: { x: rect.right, y: rect.bottom + 4 } });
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
    if (props.initial && root) {
      const rect = root.getBoundingClientRect();
      setPending({
        quote: props.initial.quote,
        where: props.initial.where,
        at: { x: rect.left + 24, y: rect.top + 40 },
      });
      setOpen(true);
      setComment(props.initial.comment ?? '');
    }
  });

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
            <Show
              when={open()}
              fallback={
                <button
                  type="button"
                  class="fixed z-50 rounded-md border border-cyan-500/60 bg-surface-overlay px-2 py-0.5 text-xs font-medium text-brand shadow-lg shadow-black/40 hover:bg-cyan-500/20"
                  style={{ left: `${clampX(p().at.x - 40, 80)}px`, top: `${p().at.y}px` }}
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
                class="fixed z-50 rounded-lg border border-bdr bg-surface-overlay p-2 text-xs shadow-xl shadow-black/50"
                style={{
                  left: `${clampX(p().at.x - POPOVER_WIDTH / 2, POPOVER_WIDTH)}px`,
                  top: `${p().at.y}px`,
                  width: `${POPOVER_WIDTH}px`,
                }}
                role="dialog"
                aria-label="Comment on the selection"
                data-testid="selection-comment-popover"
              >
                <blockquote class="mb-1.5 line-clamp-3 border-l-2 border-cyan-500/50 pl-2 text-muted">
                  {p().quote}
                </blockquote>
                <Show
                  when={!sent()}
                  fallback={
                    <p class="py-2 text-green-400" data-testid="selection-comment-sent">
                      Sent to the Manager.
                    </p>
                  }
                >
                  <textarea
                    ref={el => setTimeout(() => el.focus(), 0)}
                    class="w-full resize-y rounded border border-bdr bg-surface-card p-1.5 text-xs text-heading focus:border-cyan-500/60 focus:outline-none"
                    rows={3}
                    placeholder="Your comment for the Manager…"
                    value={comment()}
                    data-testid="selection-comment-input"
                    onInput={e => setComment(e.currentTarget.value)}
                    onKeyDown={e => {
                      if (e.key === 'Escape') {
                        e.preventDefault();
                        close();
                      } else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                        e.preventDefault();
                        void send();
                      }
                    }}
                  />
                  <Show when={failure()}>
                    {message => <p class="mt-1 text-red-400">{message()}</p>}
                  </Show>
                  <div class="mt-1.5 flex items-center gap-1.5">
                    <span class="min-w-0 flex-1 truncate text-[10px] text-muted">
                      To the Manager{props.destination ? `, ${props.destination}` : ''}
                    </span>
                    <button
                      type="button"
                      class="rounded border border-bdr px-2 py-0.5 text-secondary hover:text-heading"
                      onClick={close}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      class="rounded border border-cyan-500/60 bg-cyan-500/10 px-2 py-0.5 font-medium text-brand hover:bg-cyan-500/20 disabled:opacity-50"
                      disabled={sending() || comment().trim() === ''}
                      data-testid="selection-comment-send"
                      onClick={() => void send()}
                    >
                      {sending() ? 'Sending…' : 'Send'}
                    </button>
                  </div>
                </Show>
              </div>
            </Show>
          </Portal>
        )}
      </Show>
    </div>
  );
}

/** The diff line number of the row holding `node` (DiffViewer's first cell), if any. */
export function diffLineOf(node: Node): number | undefined {
  const el = node instanceof Element ? node : node.parentElement;
  const row = el?.closest('[role="row"]');
  const cell = row?.querySelector('[role="cell"]');
  const n = Number.parseInt(cell?.textContent ?? '', 10);
  return Number.isFinite(n) ? n : undefined;
}

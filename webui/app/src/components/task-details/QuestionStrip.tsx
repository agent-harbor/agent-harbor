/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The focused session's open questions (feedback requests), collapsed to one
 * row each at the very top of the centre column (TDP-AREQ22). A click opens
 * the question's form as an overlay that drops down over the feed, so opening
 * one does not move the centre's content.
 *
 * Too many questions (the amendment of 2026-11-19, later): at most three rows
 * show. With more, the strip's header reads `Questions 1–3 of N`, ‹ and › page
 * by whole pages, and "All N" opens a popup list of every question to jump to.
 * Opening a question shows its page, and its form gets the rest of the column.
 */

import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  onMount,
} from 'solid-js';
import type { JSX } from 'solid-js';
import type { FeedbackResponseItem } from '@agent-harbor/rest-client';

import {
  QUESTIONS_PER_PAGE,
  feedbackRequestKindLabel,
  questionPageCount,
  questionPageOf,
  questionPageSlice,
  questionStripHeader,
} from '@agent-harbor/webui-shared/viewmodel/feedback-question-vm';
import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { Present } from '../../lib/Present';

/** The form's least height before it falls back to a share of the window. */
const MIN_FORM_HEIGHT_PX = 160;
/** The gap between the strip and the form under it. */
const FORM_GAP_PX = 4;

export interface QuestionStripProps {
  questions: readonly FeedbackResponseItem[];
  /** The question whose form is open; null: none. */
  openId: string | null;
  onOpen: (id: string | null) => void;
  /** Who asks a question (the session or agent name). */
  asker: (item: FeedbackResponseItem) => string;
  /** An answer the server did not record: the question and why. */
  error?: { id: string; message: string } | null;
  /** The question whose answer is being sent again. */
  retrying?: string | null;
  onRetry?: (id: string) => void;
  /** The opened question's form. */
  form: (item: () => FeedbackResponseItem) => JSX.Element;
  /** Rows per page (the default three). */
  perPage?: number;
}

export function QuestionStrip(props: QuestionStripProps): JSX.Element {
  const perPage = () => props.perPage ?? QUESTIONS_PER_PAGE;
  const total = () => props.questions.length;
  const pages = () => questionPageCount(total(), perPage());
  const [page, setPage] = createSignal(0);
  // The page shown stays in range as questions are answered.
  const shownPage = createMemo(() => Math.min(page(), pages() - 1));
  const shown = createMemo(() => {
    const { start, end } = questionPageSlice(shownPage(), total(), perPage());
    return props.questions.slice(start, end);
  });
  const paged = () => total() > perPage();
  const [listOpen, setListOpen] = createSignal(false);
  const [formHeight, setFormHeight] = createSignal<number | null>(null);
  let root: HTMLDivElement | undefined;

  // Opening a question (a row, the list, an inbox step) shows its page. Only
  // when the open question or its place changes: a refresh of the same list
  // leaves the page the user turned to.
  const openIndex = createMemo(() =>
    props.openId ? props.questions.findIndex(item => item.id === props.openId) : -1,
  );
  createEffect(
    on(
      () => [props.openId, openIndex()] as const,
      ([, index]) => {
        if (index >= 0) setPage(questionPageOf(index, perPage()));
      },
    ),
  );

  // The open form gets the rest of the column: from under the strip to the
  // column's bottom edge.
  const measure = () => {
    const column = root?.parentElement;
    if (!root || !column) return;
    const rest =
      column.getBoundingClientRect().bottom - root.getBoundingClientRect().bottom - FORM_GAP_PX * 2;
    setFormHeight(rest >= MIN_FORM_HEIGHT_PX ? Math.floor(rest) : null);
  };
  createEffect(
    on(
      () => [props.openId, shownPage(), total()] as const,
      () => queueMicrotask(measure),
    ),
  );
  onMount(() => {
    const onPointer = (event: PointerEvent) => {
      if (listOpen() && root && !root.contains(event.target as Node)) setListOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && listOpen()) {
        setListOpen(false);
        event.preventDefault();
        event.stopPropagation();
      }
    };
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('keydown', onKey, true);
    window.addEventListener('resize', measure);
    let observer: ResizeObserver | undefined;
    if (typeof ResizeObserver !== 'undefined' && root?.parentElement) {
      observer = new ResizeObserver(() => measure());
      observer.observe(root.parentElement);
    }
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('keydown', onKey, true);
      window.removeEventListener('resize', measure);
      observer?.disconnect();
    });
  });

  const pageButton = `flex h-5 min-w-5 items-center justify-center rounded px-1 text-sm leading-none ${barIconToneClass()}`;
  const opened = () => props.questions.find(item => item.id === props.openId);

  return (
    <div
      ref={root}
      class="relative z-20 flex-none border-b border-bdr-subtle px-3 py-1.5"
      role="group"
      data-testid="feedback-requests"
      aria-label="Questions"
    >
      <Show when={paged()}>
        <div
          class="mb-1 flex items-center gap-1 text-[11px] text-secondary"
          data-testid="feedback-requests-pager"
        >
          <span class="mr-auto" data-testid="feedback-requests-header" aria-live="polite">
            {questionStripHeader(shownPage(), total(), perPage())}
          </span>
          <button
            type="button"
            class={pageButton}
            disabled={shownPage() === 0}
            aria-label="Previous questions"
            data-testid="feedback-requests-prev-page"
            onClick={() => setPage(shownPage() - 1)}
          >
            ‹
          </button>
          <button
            type="button"
            class={pageButton}
            disabled={shownPage() >= pages() - 1}
            aria-label="Next questions"
            data-testid="feedback-requests-next-page"
            onClick={() => setPage(shownPage() + 1)}
          >
            ›
          </button>
          <button
            type="button"
            class={`h-5 rounded px-1.5 ${barIconToneClass(listOpen())}`}
            aria-expanded={listOpen()}
            aria-haspopup="menu"
            data-testid="feedback-requests-all"
            onClick={() => setListOpen(open => !open)}
          >
            All {total()}
          </button>
          <Show when={listOpen()}>
            <div
              class="popup-surface absolute right-3 top-7 z-40 max-h-[60vh] w-[28rem] max-w-[calc(100%-1.5rem)] overflow-auto p-1"
              role="menu"
              aria-label="All questions"
              data-testid="feedback-requests-list"
            >
              <For each={props.questions}>
                {(item, index) => (
                  <button
                    type="button"
                    role="menuitem"
                    class="flex w-full min-w-0 items-baseline gap-2 rounded px-2 py-1.5 text-left text-xs hover:bg-surface-hover/50"
                    classList={{ 'bg-surface-hover/40': item.id === props.openId }}
                    data-testid="feedback-requests-list-item"
                    data-feedback-id={item.id}
                    onClick={() => {
                      setListOpen(false);
                      props.onOpen(item.id);
                    }}
                  >
                    <span class="w-6 flex-none text-right font-mono text-muted">
                      {index() + 1}.
                    </span>
                    <span class="flex-none text-amber-300">
                      {feedbackRequestKindLabel(item.type)}
                    </span>
                    <span class="max-w-[30%] flex-none truncate text-secondary">
                      {props.asker(item)}
                    </span>
                    <span class="min-w-0 flex-1 truncate text-heading">{item.question}</span>
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>
      </Show>
      <div class="space-y-1">
        <For each={shown()}>
          {item => {
            const open = () => props.openId === item.id;
            const failed = () => (props.error?.id === item.id ? props.error : null);
            return (
              <div class="flex min-w-0 items-stretch gap-1">
                <button
                  type="button"
                  class="flex w-full min-w-0 items-center gap-2 rounded border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-left text-xs transition-colors hover:bg-amber-500/20 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-amber-400/60"
                  aria-expanded={open()}
                  data-testid={`feedback-request-${item.id}`}
                  onClick={() => props.onOpen(open() ? null : item.id)}
                >
                  {/* From the user's side a request is a question from the
                      agent (TDP-AREQ22, amended 2026-11-19, later):
                      "Question" ("Notice"), who asks, the title. */}
                  <span
                    class="flex-none rounded bg-amber-500/20 px-1 text-[10px] text-amber-300"
                    data-testid={`feedback-request-kind-${item.id}`}
                  >
                    {feedbackRequestKindLabel(item.type)}
                  </span>
                  <span
                    class="max-w-[30%] flex-none truncate text-secondary"
                    data-testid={`feedback-request-asker-${item.id}`}
                  >
                    {props.asker(item)}
                  </span>
                  <span class="min-w-0 flex-1 truncate text-heading">{item.question}</span>
                  {/* An answer the server did not record, on the row itself
                      (not only in the form or a log). */}
                  <Present when={failed()}>
                    {error => (
                      <span
                        class="max-w-[45%] flex-none truncate text-red-300"
                        title={error().message}
                        role="alert"
                        data-testid={`feedback-request-row-error-${item.id}`}
                      >
                        Not sent: {error().message}
                      </span>
                    )}
                  </Present>
                  <span class="flex-none text-muted" aria-hidden="true">
                    {open() ? '▴' : '▾'}
                  </span>
                </button>
                <Show when={failed()}>
                  <button
                    type="button"
                    class="flex-none rounded border border-red-500/40 bg-red-500/10 px-2 text-xs text-red-300 transition-colors hover:bg-red-500/20 disabled:opacity-60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-red-400/60"
                    disabled={props.retrying === item.id}
                    data-testid={`feedback-request-retry-${item.id}`}
                    onClick={() => props.onRetry?.(item.id)}
                  >
                    {props.retrying === item.id ? 'Sending…' : 'Retry'}
                  </button>
                </Show>
              </div>
            );
          }}
        </For>
      </div>
      <Present when={opened()}>
        {item => (
          <div
            class="absolute inset-x-3 top-full mt-1 overflow-y-auto rounded-lg shadow-2xl shadow-black/50"
            classList={{ 'max-h-[70vh]': formHeight() === null }}
            style={formHeight() === null ? undefined : { 'max-height': `${formHeight()}px` }}
            data-testid={`feedback-request-form-${item().id}`}
          >
            {props.form(item)}
          </div>
        )}
      </Present>
    </div>
  );
}

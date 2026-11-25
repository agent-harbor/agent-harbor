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
import { Present } from '@agent-harbor/webui-shared/components/common/Present';

/**
 * The kind word's colour: a question is the question amber, a notice (an
 * `information` request, nothing to answer) the informational blue, so the
 * two never read alike. Shared with the opened form's eyebrow
 * (FeedbackResponse).
 */
export function feedbackKindTextClass(type: string): string {
  return feedbackRequestKindLabel(type) === 'Notice'
    ? 'text-status-active-text'
    : 'text-question-fg';
}

/** The kind word as a chip (the strip's rows): its colour on its own tint. */
function feedbackKindChipClass(type: string): string {
  return feedbackRequestKindLabel(type) === 'Notice'
    ? 'bg-status-active/15 text-status-active-text'
    : 'bg-question-chip-bg text-question-fg';
}

/** The form's least height before it falls back to a share of the window. */
const MIN_FORM_HEIGHT_PX = 160;

/** A 14 px chevron: ‹ › of the pager, ▾ ▴ of a row. */
function Chevron(props: { direction: 'left' | 'right' | 'down' | 'up' }): JSX.Element {
  const points = {
    left: '10 4 6 8 10 12',
    right: '6 4 10 8 6 12',
    down: '4 6 8 10 12 6',
    up: '4 10 8 6 12 10',
  }[props.direction];
  return (
    <svg
      class="h-3.5 w-3.5"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.75"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <polyline points={points} />
    </svg>
  );
}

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
  /**
   * The element below the strip the open form stops above (the centre's dock:
   * the composer and the request cards); none: the column's bottom edge.
   */
  bottomEdge?: () => Element | undefined;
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
  const inBar = (id: string) => shown().some(item => item.id === id);
  const askersDiffer = createMemo(() => new Set(props.questions.map(props.asker)).size > 1);
  const [listOpen, setListOpen] = createSignal(false);
  const [formHeight, setFormHeight] = createSignal<number | null>(null);
  let root: HTMLDivElement | undefined;
  let rows: HTMLDivElement | undefined;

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

  // The open form gets the rest of the column: from the rows' bottom edge to
  // the top of the column's bottom dock (the composer and the request cards,
  // which it must not cover), else to the column's bottom edge. Its bottom
  // edge settles on that line (POP-54): the composer's field is 8 px under it,
  // and no sliver of the feed (the Working · Stop strip) shows in between.
  const measure = () => {
    const column = root?.parentElement;
    if (!root || !rows || !column) return;
    const edge = props.bottomEdge?.();
    const limit = edge ? edge.getBoundingClientRect().top : column.getBoundingClientRect().bottom;
    const rest = limit - rows.getBoundingClientRect().bottom;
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
      // The dock grows with a multi-line instruction or a request card.
      createEffect(() => {
        const edge = props.bottomEdge?.();
        if (edge) observer?.observe(edge);
      });
    }
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('keydown', onKey, true);
      window.removeEventListener('resize', measure);
      observer?.disconnect();
    });
  });

  // The pager's controls are the shared bordered button at the 24 px
  // minimum target (FB-47): ‹ › square icon buttons, disabled at the ends.
  const pageButton = 'btn btn-secondary btn-sm w-6 px-0 disabled:text-muted';
  const opened = () => props.questions.find(item => item.id === props.openId);

  return (
    <div
      ref={root}
      class="center-column relative z-20 flex-none border-b border-bdr-subtle bg-surface-section py-1.5 [--center-column-pad:0.75rem]"
      role="group"
      data-testid="feedback-requests"
      aria-label="Questions"
    >
      <Show when={paged()}>
        <div
          class="relative mb-1 flex items-center gap-1 text-xs text-secondary"
          data-testid="feedback-requests-pager"
        >
          <span
            class="mr-auto tabular-nums"
            data-testid="feedback-requests-header"
            aria-live="polite"
          >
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
            <Chevron direction="left" />
          </button>
          <button
            type="button"
            class={pageButton}
            disabled={shownPage() >= pages() - 1}
            aria-label="Next questions"
            data-testid="feedback-requests-next-page"
            onClick={() => setPage(shownPage() + 1)}
          >
            <Chevron direction="right" />
          </button>
          <button
            type="button"
            // Open is the fill alone, as on every other trigger: the focus
            // ring only while it is closed (bar-icon-button's rule).
            class="btn btn-secondary btn-sm tabular-nums aria-expanded:bg-surface-hover aria-expanded:focus-visible:outline-none"
            aria-expanded={listOpen()}
            aria-haspopup="menu"
            data-testid="feedback-requests-all"
            onClick={() => setListOpen(open => !open)}
          >
            All {total()}
          </button>
          <Show when={listOpen()}>
            <div
              // As wide as the strip, so the titles keep their room.
              class="popup-surface absolute inset-x-0 top-full z-40 mt-1 max-h-[60vh] overflow-auto p-1"
              role="menu"
              aria-label="All questions"
              data-testid="feedback-requests-list"
            >
              <For each={props.questions}>
                {(item, index) => (
                  <button
                    type="button"
                    role="menuitem"
                    class="popup-item min-w-0 items-baseline"
                    aria-current={item.id === props.openId ? 'true' : undefined}
                    data-testid="feedback-requests-list-item"
                    data-feedback-id={item.id}
                    onClick={() => {
                      setListOpen(false);
                      props.onOpen(item.id);
                    }}
                  >
                    {/* The rows the bar shows now: a leading dot. */}
                    <span
                      class="h-1.5 w-1.5 flex-none self-center rounded-full"
                      classList={{ 'bg-brand-primary': inBar(item.id) }}
                      title={inBar(item.id) ? 'In the bar' : undefined}
                      data-testid={inBar(item.id) ? 'feedback-requests-list-in-bar' : undefined}
                    />
                    <span class="w-6 flex-none text-right tabular-nums text-secondary">
                      {index() + 1}.
                    </span>
                    <span class={`w-16 flex-none font-medium ${feedbackKindTextClass(item.type)}`}>
                      {feedbackRequestKindLabel(item.type)}
                    </span>
                    {/* The asker only when the askers differ. */}
                    <Show when={askersDiffer()}>
                      <span class="max-w-[30%] flex-none truncate text-secondary">
                        {props.asker(item)}
                      </span>
                    </Show>
                    <span class="min-w-0 flex-1 truncate text-heading">{item.question}</span>
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>
      </Show>
      {/* The rows and the open form: the form hangs from the rows' bottom edge
          and shares their sides exactly (FB-26, FB-27, POP-54), over the
          strip's bottom padding and rule, so no gap or second edge runs
          under the open row. */}
      <div class="relative">
        <div ref={rows} class="@container space-y-1" data-testid="feedback-requests-rows">
          <For each={shown()}>
            {item => {
              const open = () => props.openId === item.id;
              const failed = () => (props.error?.id === item.id ? props.error : null);
              return (
                <div class="flex min-w-0 items-stretch gap-1">
                  <button
                    type="button"
                    // A tinted row with no edge: a full frame on every row stacked
                    // seven parallel lines in a hundred px, and a left bar is the
                    // cliché the design avoids; the kind chip says "Question"
                    // (Design-System.md, "Borders", "No left-edge accent bars").
                    class="flex min-h-7 w-full min-w-0 items-center gap-2 rounded px-2 py-1 text-left text-[13px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand focus-visible:ring-offset-1 focus-visible:ring-offset-surface-section"
                    classList={{
                      'bg-question-bg hover:bg-question-bg-open': !open(),
                      'bg-question-bg-open': open(),
                    }}
                    aria-expanded={open()}
                    data-testid={`feedback-request-${item.id}`}
                    onClick={() => props.onOpen(open() ? null : item.id)}
                  >
                    {/* From the user's side a request is a question from the
                      agent (TDP-AREQ22, amended 2026-11-19, later):
                      "Question" ("Notice"), who asks, the title. */}
                    <span
                      class={`flex-none rounded px-1.5 py-px text-[11px] font-medium leading-4 ${feedbackKindChipClass(item.type)}`}
                      data-testid={`feedback-request-kind-${item.id}`}
                    >
                      {feedbackRequestKindLabel(item.type)}
                    </span>
                    {/* A failed row in a narrow column gives the asker's room
                      to the title (FB-30); the asker stays in the tooltip. */}
                    <span
                      class="max-w-[25%] min-w-0 shrink truncate text-xs text-secondary"
                      classList={{ '@max-[35rem]:hidden': !!failed() }}
                      title={props.asker(item)}
                      data-testid={`feedback-request-asker-${item.id}`}
                    >
                      {props.asker(item)}
                    </span>
                    <span
                      class="min-w-0 flex-1 truncate text-heading"
                      classList={{ 'min-w-[30%]': !!failed() }}
                    >
                      {item.question}
                    </span>
                    {/* An answer the server did not record, on the row itself
                      (not only in the form or a log). */}
                    <Present when={failed()}>
                      {error => (
                        <span
                          class="max-w-[45%] min-w-0 shrink truncate text-xs text-status-error-text"
                          title={`Not sent: ${error().message}`}
                          role="alert"
                          data-testid={`feedback-request-row-error-${item.id}`}
                        >
                          {/* Narrow: "Not sent" only; the reason is in the
                            tooltip and the open form's alert band. */}
                          Not sent<span class="@max-[35rem]:hidden">: {error().message}</span>
                        </span>
                      )}
                    </Present>
                    <span class="ml-auto flex-none text-secondary">
                      <Chevron direction={open() ? 'up' : 'down'} />
                    </span>
                  </button>
                  <Show when={failed()}>
                    <button
                      type="button"
                      class="btn btn-danger btn-sm h-auto min-h-7 flex-none"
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
              class="popup-surface absolute inset-x-0 top-full flex flex-col overflow-y-auto"
              classList={{ 'max-h-[70vh]': formHeight() === null }}
              style={formHeight() === null ? undefined : { 'max-height': `${formHeight()}px` }}
              data-testid={`feedback-request-form-${item().id}`}
            >
              {props.form(item)}
            </div>
          )}
        </Present>
      </div>
    </div>
  );
}

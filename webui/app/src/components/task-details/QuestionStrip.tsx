/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The focused session's open questions (feedback requests), collapsed to one
 * row each at the very top of the centre column (TDP-AREQ22). A click opens
 * the row in place: the row grows into the question's form, its header
 * staying where it was (FB-26). The strip grows over the feed, so opening one
 * does not move the centre's content.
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
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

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
 * two never read alike (the "All N" list).
 */
function feedbackKindTextClass(type: string): string {
  return type === 'information' ? 'text-status-active-text' : 'text-question-fg';
}

/** The kind word as a chip (the strip's rows): its colour on its own tint. */
function feedbackKindChipClass(type: string): string {
  return type === 'information'
    ? 'bg-status-active/15 text-status-active-text'
    : 'bg-question-chip-bg text-question-fg';
}

/** A row's unrecorded answer, with the server's reason. */
const notSent = (reason: string): string =>
  format(
    t({
      comment: "An answer the server did not record; reason is the server's message",
    })`Not sent: ${reason}`,
  );

/** The form's least height before it falls back to a share of the window. */
const MIN_FORM_HEIGHT_PX = 160;

/** A 14 px chevron: ‹ › of the pager, ▾ ▴ of a row. */
function Chevron(props: { direction: 'left' | 'right' | 'down' | 'up' }): JSX.Element {
  // A function: a row's chevron turns as it opens and closes.
  const points = () =>
    ({
      left: '10 4 6 8 10 12',
      right: '6 4 10 8 6 12',
      down: '4 6 8 10 12 6',
      up: '4 10 8 6 12 10',
    })[props.direction];
  return (
    <svg
      class="h-3.5 w-3.5"
      // ‹ › point back and forward: they mirror in a locale written right to left.
      classList={{ 'rtl:-scale-x-100': props.direction === 'left' || props.direction === 'right' }}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.75"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <polyline points={points()} />
    </svg>
  );
}

/**
 * How long a row's body takes to grow or shrink: its CSS transition (the
 * motion tokens, `.question-expand` in app.css). The one place the strip
 * reads its motion timing; 0 when motion is off (or reduced to a hundredth
 * of a millisecond), and then a row closes at once.
 */
export function expandTransitionMs(element: Element | undefined): number {
  if (!element || typeof getComputedStyle !== 'function') return 0;
  const style = getComputedStyle(element);
  const longest = (value: string) =>
    Math.max(
      0,
      ...value.split(',').map(part => {
        const time = parseFloat(part);
        if (!Number.isFinite(time)) return 0;
        return part.trim().endsWith('ms') ? time : time * 1000;
      }),
    );
  const total = longest(style.transitionDuration) + longest(style.transitionDelay);
  return total < 1 ? 0 : total;
}

interface QuestionRowProps {
  item: FeedbackResponseItem;
  open: boolean;
  failed: { id: string; message: string } | null;
  retrying: boolean;
  asker: string;
  /** The open form's room (QuestionStrip `measure`); null: a share of the window. */
  formMaxHeight: number | null;
  onToggle: (open: boolean) => void;
  onRetry: () => void;
  /** The row's growing body came (true) or went (false). */
  onBody: (body: HTMLElement, mounted: boolean) => void;
  form: () => JSX.Element;
  /** What else the row shows beside its header (the Manager's chip or "Manager composing"). */
  extras?: (() => JSX.Element) | undefined;
  /** Its form takes the focus on its first control when it opens (the inbox's Next). */
  focusForm?: boolean;
  /** The form took the focus. */
  onFormFocused?: (() => void) | undefined;
}

/**
 * The open form's first control: the question's own controls first (a
 * reframed question's form leads with the original question and the asking
 * session's view), else anything in the form that takes focus.
 */
const FORM_CONTROL =
  'input:not([disabled]), textarea:not([disabled]), select:not([disabled]), button:not([disabled]), iframe, [tabindex]:not([tabindex="-1"])';

function firstFormControl(form: HTMLElement): HTMLElement | null {
  return (
    form.querySelector<HTMLElement>(`[data-question-controls] :is(${FORM_CONTROL})`) ??
    form.querySelector<HTMLElement>(FORM_CONTROL)
  );
}

/**
 * One question: collapsed, a tinted row; open, the same row grown in place
 * (FB-26): its header stays where it was (the kind chip, who asks, the
 * question, now wrapping in full) and the form grows under it, in height,
 * at the motion tokens. Closing shrinks it back into the row.
 */
function QuestionRow(props: QuestionRowProps): JSX.Element {
  // Mounted: the body is in the page (open, or still closing). Expanded: it
  // has its full height. A row that is open when it appears (a page turn to
  // the open question, a reload) shows its form at once.
  const [mounted, setMounted] = createSignal(props.open);
  const [expanded, setExpanded] = createSignal(props.open);
  let header: HTMLButtonElement | undefined;
  let body: HTMLDivElement | undefined;
  let closing: (() => void) | undefined;

  createEffect(
    on(
      () => props.open,
      open => {
        closing?.();
        closing = undefined;
        if (open) {
          // Reopened while closing: grow back from where it is.
          if (mounted() && body?.isConnected) setExpanded(true);
          else setMounted(true);
          return;
        }
        setExpanded(false);
        const ms = expandTransitionMs(body);
        if (ms === 0) {
          setMounted(false);
          return;
        }
        const done = () => {
          closing?.();
          closing = undefined;
          setMounted(false);
        };
        const onEnd = (event: TransitionEvent) => {
          if (event.target === body) done();
        };
        const timer = setTimeout(done, ms + 50);
        body?.addEventListener('transitionend', onEnd);
        const element = body;
        closing = () => {
          clearTimeout(timer);
          element?.removeEventListener('transitionend', onEnd);
        };
      },
      { defer: true },
    ),
  );
  onCleanup(() => closing?.());

  // The inbox's Next landed here (TDP-AREQ26 "The form first"): once the form
  // is in the page, its first control takes the focus.
  let form: HTMLDivElement | undefined;
  createEffect(() => {
    if (!props.focusForm || !mounted()) return;
    queueMicrotask(() => {
      // Done either way: a form with no control to focus does not keep the
      // request pending for the next time it opens.
      const control = form && firstFormControl(form);
      control?.focus({ preventScroll: false });
      props.onFormFocused?.();
    });
  });

  return (
    <div
      class="question-row"
      data-open={mounted() ? '' : undefined}
      data-testid={`feedback-request-row-${props.item.id}`}
      onKeyDown={event => {
        // Escape closes the open row from its header or its form, and the
        // focus goes back to the header (a full-screen viewer over it
        // answers its own Escape first).
        if (event.key !== 'Escape' || !props.open || event.defaultPrevented) return;
        event.preventDefault();
        props.onToggle(false);
        header?.focus();
      }}
    >
      <div class="flex min-w-0 items-stretch gap-1">
        <button
          ref={header}
          type="button"
          // A tinted row with no edge: a full frame on every row stacked
          // seven parallel lines in a hundred px, and a left bar is the
          // cliché the design avoids; the kind chip says "Question"
          // (Design-System.md, "Borders", and its rule against accent bars
          // on the left edge). Open, it is the header of the grown row: it
          // stays in place, and the question wraps in full under the same
          // first line.
          class="flex min-h-7 w-full min-w-0 items-start gap-2 rounded px-2 py-1 text-start text-[13px] leading-5 transition-colors focus-ring focus-visible:ring-offset-1 focus-visible:ring-offset-surface-section"
          classList={{
            'bg-question-bg hover:bg-question-bg-open': !mounted(),
            'bg-question-bg-open rounded-b-none': mounted(),
          }}
          aria-expanded={props.open}
          data-testid={`feedback-request-${props.item.id}`}
          onClick={() => props.onToggle(!props.open)}
        >
          {/* From the user's side a request is a question from the
            agent (TDP-AREQ22, amended 2026-11-19, later):
            "Question" ("Notice"), who asks, the title. */}
          <span
            class={`my-px flex-none rounded px-1.5 py-px text-[11px] font-medium leading-4 ${feedbackKindChipClass(props.item.type)}`}
            data-testid={`feedback-request-kind-${props.item.id}`}
          >
            {feedbackRequestKindLabel(props.item.type)}
          </span>
          {/* A failed row in a narrow column gives the asker's room
            to the title (FB-30); the asker stays in the tooltip. */}
          <span
            class="max-w-[25%] min-w-0 shrink truncate text-xs leading-5 text-secondary"
            classList={{ '@max-[35rem]:hidden': !!props.failed }}
            title={props.asker}
            data-testid={`feedback-request-asker-${props.item.id}`}
            dir="auto"
          >
            {props.asker}
          </span>
          <span
            class="min-w-0 flex-1 text-heading"
            classList={{
              truncate: !props.open,
              'break-words': props.open,
              'min-w-[30%]': !!props.failed,
            }}
            data-testid={`feedback-request-question-${props.item.id}`}
            dir="auto"
          >
            {props.item.question}
          </span>
          {/* An answer the server did not record, on the row itself
            (not only in the form or a log). */}
          <Present when={props.failed}>
            {error => (
              <span
                class="max-w-[45%] min-w-0 shrink truncate text-xs leading-5 text-status-error-text"
                title={notSent(error().message)}
                role="alert"
                data-testid={`feedback-request-row-error-${props.item.id}`}
              >
                {/* Narrow: "Not sent" only; the reason is in the
                  tooltip and the open form's alert band. */}
                <span class="@max-[35rem]:hidden">{notSent(error().message)}</span>
                <span class="hidden @max-[35rem]:inline">{format(t`Not sent`)}</span>
              </span>
            )}
          </Present>
          <span class="ms-auto flex h-5 flex-none items-center text-secondary">
            <Chevron direction={props.open ? 'up' : 'down'} />
          </span>
        </button>
        {props.extras?.()}
        <Show when={props.failed}>
          <button
            type="button"
            class="btn btn-danger btn-sm h-auto min-h-7 flex-none"
            disabled={props.retrying}
            data-testid={`feedback-request-retry-${props.item.id}`}
            onClick={() => props.onRetry()}
          >
            {props.retrying ? format(t`Sending…`) : format(t`Retry`)}
          </button>
        </Show>
      </div>
      <Show when={mounted()}>
        <div
          ref={element => {
            body = element;
            props.onBody(element, true);
            onCleanup(() => props.onBody(element, false));
            // Grow from the collapsed row: the 0 height is laid out first.
            if (!expanded())
              queueMicrotask(() => {
                void element.offsetHeight;
                setExpanded(props.open);
              });
          }}
          class="question-expand"
          data-expanded={expanded() ? '' : undefined}
          data-testid={`feedback-request-body-${props.item.id}`}
        >
          <div>
            {/* The form scrolls inside the room the column has; its action
                row stays at the bottom edge (FB-28). */}
            <div
              ref={form}
              class="flex flex-col overflow-y-auto"
              classList={{ 'max-h-[70vh]': props.formMaxHeight === null }}
              style={
                props.formMaxHeight === null
                  ? undefined
                  : { 'max-height': `${props.formMaxHeight}px` }
              }
              data-testid={`feedback-request-form-${props.item.id}`}
              data-question-form=""
            >
              {props.form()}
            </div>
          </div>
        </div>
      </Show>
    </div>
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
  /** What else a row shows beside its header (the Manager's chip or "Manager composing"). */
  rowExtras?: (item: FeedbackResponseItem) => JSX.Element;
  /** The question whose form takes the focus when it opens (the inbox's Next landed on it). */
  focusFormOf?: string | null;
  /** That form took the focus. */
  onFormFocused?: () => void;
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
  const shownIds = createMemo(() => shown().map(item => item.id));
  const paged = () => total() > perPage();
  const inBar = (id: string) => shown().some(item => item.id === id);
  const askersDiffer = createMemo(() => new Set(props.questions.map(props.asker)).size > 1);
  const [listOpen, setListOpen] = createSignal(false);
  const [formHeight, setFormHeight] = createSignal<number | null>(null);
  let slot: HTMLDivElement | undefined;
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

  // An open row grows in place, over the feed: the strip's slot in the
  // column keeps the collapsed strip's height while any row is open (or
  // still closing), so opening one does not move the centre's content.
  const bodies = new Set<HTMLElement>();
  const [openRows, setOpenRows] = createSignal(0);
  const [slotHeight, setSlotHeight] = createSignal<number | null>(null);
  const bodiesHeight = () => [...bodies].reduce((sum, body) => sum + body.offsetHeight, 0);

  // The open form gets the rest of the column: from the collapsed strip's
  // bottom edge to the top of the column's bottom dock (the composer and the
  // request cards, which it must not cover), else to the column's bottom
  // edge. The grown strip's bottom edge settles on that line (POP-54): the
  // composer's field is 8 px under it, and no sliver of the feed (the
  // Working · Stop strip) shows in between.
  const measure = () => {
    const column = slot?.parentElement;
    if (!slot || !root || !rows || !column) return;
    setSlotHeight(bodies.size > 0 ? root.offsetHeight - bodiesHeight() : null);
    const edge = props.bottomEdge?.();
    const limit = edge ? edge.getBoundingClientRect().top : column.getBoundingClientRect().bottom;
    const style = getComputedStyle(root);
    const tail =
      (parseFloat(style.paddingBottom) || 0) + (parseFloat(style.borderBottomWidth) || 0);
    const rest = limit - (rows.getBoundingClientRect().bottom - bodiesHeight()) - tail;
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
    // `measure` resizes what the observer watches (the strip, through the
    // form's max-height and the slot's height). Run inside the observer's
    // callback, that change lands in the same frame's observation round and
    // the browser reports "ResizeObserver loop completed with undelivered
    // notifications" (the dev overlay, then, covers the page). So the
    // callback only asks for one measure in the next frame: its writes are
    // laid out and observed in that frame, and a measure that changes
    // nothing (the signals keep equal values) ends the round.
    let frame = 0;
    const measureNextFrame = () => {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        measure();
      });
    };
    let observer: ResizeObserver | undefined;
    if (typeof ResizeObserver !== 'undefined' && slot?.parentElement) {
      observer = new ResizeObserver(measureNextFrame);
      observer.observe(slot.parentElement);
      // The strip itself: the pager comes and goes, a row grows.
      if (root) observer.observe(root);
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
      if (frame) cancelAnimationFrame(frame);
    });
  });

  // The pager's controls are the shared bordered button at the 24 px
  // minimum target (FB-47): ‹ › square icon buttons, disabled at the ends.
  const pageButton = 'btn btn-secondary btn-sm w-6 px-0 disabled:text-muted';

  return (
    // The slot: in the column's flow, above the feed (z-20); while a row is
    // open it keeps the collapsed height and the strip grows out of it.
    <div
      ref={slot}
      class="relative z-20 flex-none"
      style={openRows() > 0 && slotHeight() !== null ? { height: `${slotHeight()}px` } : undefined}
      data-testid="feedback-requests-slot"
    >
      <div
        ref={root}
        class="center-column relative border-b border-bdr-subtle bg-surface-section py-1.5 [--center-column-pad:0.75rem]"
        // While a row is open the strip lies over the feed: the popup shadow
        // under its bottom rule, so the feed line it covers reads as under it.
        classList={{ 'shadow-[var(--shadow-popup)]': openRows() > 0 }}
        role="group"
        data-testid="feedback-requests"
        aria-label={format(t`Questions`)}
        // On a touch screen the rows and their forms' controls are 44 px
        // targets (WebUI-PRD.md WUI-PHONE-AREQ1; the rule is in app.css).
        data-touch-targets=""
      >
        <Show when={paged()}>
          <div
            class="relative mb-1 flex items-center gap-1 text-xs text-secondary"
            data-testid="feedback-requests-pager"
          >
            <span
              class="me-auto tabular-nums"
              data-testid="feedback-requests-header"
              aria-live="polite"
            >
              {questionStripHeader(shownPage(), total(), perPage())}
            </span>
            <button
              type="button"
              class={pageButton}
              disabled={shownPage() === 0}
              aria-label={format(t`Previous questions`)}
              data-testid="feedback-requests-prev-page"
              onClick={() => setPage(shownPage() - 1)}
            >
              <Chevron direction="left" />
            </button>
            <button
              type="button"
              class={pageButton}
              disabled={shownPage() >= pages() - 1}
              aria-label={format(t`Next questions`)}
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
              {(() => {
                const count = total();
                return format(tn('All {$count}', 'All {$count}', { count }));
              })()}
            </button>
            <Show when={listOpen()}>
              <div
                // As wide as the strip, so the titles keep their room.
                class="popup-surface absolute inset-x-0 top-full z-40 mt-1 max-h-[60vh] overflow-auto p-1"
                role="menu"
                aria-label={format(t`All questions`)}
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
                        title={inBar(item.id) ? format(t`In the bar`) : undefined}
                        data-testid={inBar(item.id) ? 'feedback-requests-list-in-bar' : undefined}
                      />
                      <span class="w-6 flex-none text-end tabular-nums text-secondary">
                        {index() + 1}.
                      </span>
                      <span
                        class={`w-16 flex-none font-medium ${feedbackKindTextClass(item.type)}`}
                      >
                        {feedbackRequestKindLabel(item.type)}
                      </span>
                      {/* The asker only when the askers differ. */}
                      <Show when={askersDiffer()}>
                        <span class="max-w-[30%] flex-none truncate text-secondary" dir="auto">
                          {props.asker(item)}
                        </span>
                      </Show>
                      <span class="min-w-0 flex-1 truncate text-heading" dir="auto">
                        {item.question}
                      </span>
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </div>
        </Show>
        {/* The rows; an open row grows in place into its form (FB-26). */}
        <div ref={rows} class="@container space-y-1" data-testid="feedback-requests-rows">
          {/* By id: a refresh of the same questions (new objects) keeps each
            row, and an open row keeps its form and what was typed in it. */}
          <For each={shownIds()}>
            {id => {
              const item = () => props.questions.find(question => question.id === id)!;
              return (
                <Show when={props.questions.some(question => question.id === id)}>
                  <QuestionRow
                    item={item()}
                    open={props.openId === id}
                    failed={props.error?.id === id ? props.error : null}
                    retrying={props.retrying === id}
                    asker={props.asker(item())}
                    formMaxHeight={formHeight()}
                    onToggle={open => props.onOpen(open ? id : null)}
                    onRetry={() => props.onRetry?.(id)}
                    onBody={(body, mounted) => {
                      if (mounted) bodies.add(body);
                      else bodies.delete(body);
                      setOpenRows(bodies.size);
                      measure();
                    }}
                    form={() => props.form(item)}
                    extras={props.rowExtras ? () => props.rowExtras!(item()) : undefined}
                    focusForm={props.focusFormOf === id && props.openId === id}
                    onFormFocused={props.onFormFocused}
                  />
                </Show>
              );
            }}
          </For>
        </div>
      </div>
    </div>
  );
}

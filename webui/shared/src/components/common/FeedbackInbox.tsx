/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeedbackInbox — Standing notification inbox for agent feedback requests.
 *
 * A bell icon with counter badge in the header bar. Clicking opens a
 * dropdown panel listing all pending feedback requests across all tasks.
 * Users respond inline; answered requests are dismissed.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export type FeedbackType = 'question' | 'options' | 'confirmation' | 'information';

export type MediaType = 'image' | 'video' | 'url';

export interface MediaAttachment {
  type: MediaType;
  src: string;
  width?: number;
  height?: number;
  caption?: string;
}

export interface FeedbackOption {
  id: string;
  label: string;
  attachments?: MediaAttachment[];
}

export interface FeedbackRequest {
  id: string;
  taskId: string;
  taskName: string;
  sessionName: string;
  type: FeedbackType;
  /** Markdown-formatted question text */
  question: string;
  /** Media attachments on the question itself */
  attachments?: MediaAttachment[];
  options?: FeedbackOption[];
  createdAt: string;
}

export interface FeedbackInboxProps {
  /** Pending feedback requests across all tasks */
  requests: FeedbackRequest[];
  /** Called when user responds to a feedback request */
  onRespond: (
    requestId: string,
    response: { text?: string; selectedOptionId?: string; confirmed?: boolean },
  ) => void;
  /** Called when user dismisses an information request */
  onDismiss: (requestId: string) => void;
}

// =============================================================================
// Sub-components
// =============================================================================

/** Renders media attachments — side-by-side if they fit, carousel if not. */
function MediaGallery(props: { attachments: MediaAttachment[]; compact?: boolean }): JSX.Element {
  const [carouselIdx, setCarouselIdx] = createSignal(0);

  // Determine if we need carousel (total width > 360px which is the panel width)
  const totalWidth = () => props.attachments.reduce((sum, a) => sum + (a.width ?? 200), 0);
  const useCarousel = () => totalWidth() > 340;
  const maxH = () => (props.compact ? 120 : 200);

  return (
    <div class="mt-1.5 mb-1.5">
      <Show
        when={useCarousel()}
        fallback={
          <div class="flex gap-1.5 overflow-x-auto">
            <For each={props.attachments}>
              {att => <MediaItem attachment={att} maxHeight={maxH()} />}
            </For>
          </div>
        }
      >
        {/* Carousel mode */}
        <div class="relative">
          <MediaItem attachment={props.attachments[carouselIdx()]!} maxHeight={maxH()} />
          <Show when={props.attachments.length > 1}>
            <div class="flex items-center justify-between mt-1">
              <button
                onClick={() => setCarouselIdx(i => Math.max(0, i - 1))}
                disabled={carouselIdx() === 0}
                class="btn btn-ghost btn-sm"
              >
                ← prev
              </button>
              <span class="text-[11px] tabular-nums text-secondary">
                {carouselIdx() + 1} / {props.attachments.length}
              </span>
              <button
                onClick={() => setCarouselIdx(i => Math.min(props.attachments.length - 1, i + 1))}
                disabled={carouselIdx() === props.attachments.length - 1}
                class="btn btn-ghost btn-sm"
              >
                next →
              </button>
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
}

/** Renders a single media attachment. */
function MediaItem(props: { attachment: MediaAttachment; maxHeight: number }): JSX.Element {
  const a = props.attachment;
  const w = () => a.width ?? 'auto';
  const h = () => Math.min(a.height ?? props.maxHeight, props.maxHeight);

  return (
    <div class="flex-shrink-0">
      <Show when={a.type === 'image'}>
        <img
          src={a.src}
          alt={a.caption ?? ''}
          class="rounded border border-bdr object-contain"
          style={{
            'max-width': '100%',
            'max-height': `${h()}px`,
            width: typeof w() === 'number' ? `${w()}px` : 'auto',
          }}
        />
      </Show>
      <Show when={a.type === 'video'}>
        <video
          src={a.src}
          controls
          class="rounded border border-bdr"
          style={{ 'max-width': '100%', 'max-height': `${h()}px` }}
        />
      </Show>
      <Show when={a.type === 'url'}>
        <iframe
          src={a.src}
          class="rounded border border-bdr bg-surface-inset"
          style={{
            width: typeof w() === 'number' ? `${w()}px` : '100%',
            height: `${h()}px`,
            'max-width': '100%',
          }}
          sandbox="allow-same-origin allow-scripts"
          title={a.caption ?? 'Embedded content'}
        />
      </Show>
      <Show when={a.caption}>
        <span class="mt-0.5 block text-[11px] text-secondary">{a.caption}</span>
      </Show>
    </div>
  );
}

function FeedbackItem(props: {
  request: FeedbackRequest;
  onRespond: FeedbackInboxProps['onRespond'];
  onDismiss: FeedbackInboxProps['onDismiss'];
}): JSX.Element {
  const [text, setText] = createSignal('');
  const [selectedOption, setSelectedOption] = createSignal<string | null>(null);
  const r = props.request;

  function submit() {
    if (r.type === 'question') {
      if (text().trim()) props.onRespond(r.id, { text: text().trim() });
    } else if (r.type === 'options') {
      const opt = selectedOption();
      if (opt) props.onRespond(r.id, { selectedOptionId: opt });
    } else if (r.type === 'confirmation') {
      // handled by buttons
    } else {
      props.onDismiss(r.id);
    }
  }

  return (
    <div class="border-b border-bdr-subtle px-3 py-2.5">
      {/* Context */}
      <div class="flex items-center gap-1.5 mb-1.5">
        <span class="h-1.5 w-1.5 flex-shrink-0 rounded-full bg-question-edge" />
        <span class="truncate text-[11px] text-secondary">{r.taskName}</span>
        <span class="text-[11px] text-secondary">·</span>
        <span class="truncate text-[11px] text-secondary">{r.sessionName}</span>
      </div>

      {/* Question */}
      <p class="mb-2 text-[13px] leading-relaxed text-primary">{r.question}</p>

      {/* Question media attachments */}
      <Show when={r.attachments && r.attachments.length > 0}>
        <MediaGallery attachments={r.attachments!} />
      </Show>

      {/* Response form */}
      <Show when={r.type === 'question'}>
        <div class="flex gap-1.5">
          <input
            type="text"
            value={text()}
            onInput={e => setText(e.currentTarget.value)}
            onKeyDown={e => {
              if (e.key === 'Enter') submit();
            }}
            placeholder="Type your answer…"
            class="h-7 flex-1 rounded border border-bdr-interactive bg-surface-input px-2 text-xs text-primary placeholder:text-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand"
          />
          <button onClick={submit} disabled={!text().trim()} class="btn btn-primary btn-sm h-7">
            Send
          </button>
        </div>
      </Show>

      <Show when={r.type === 'options' && r.options}>
        <div class="space-y-1.5">
          <For each={r.options}>
            {opt => (
              <button
                onClick={() => {
                  setSelectedOption(opt.id);
                  props.onRespond(r.id, { selectedOptionId: opt.id });
                }}
                class={`w-full cursor-pointer rounded border px-2 py-1.5 text-left text-xs text-primary transition-colors ${
                  selectedOption() === opt.id
                    ? 'border-brand bg-brand/10'
                    : 'border-bdr-interactive hover:bg-surface-hover'
                }`}
              >
                <span class="font-medium">{opt.label}</span>
                <Show when={opt.attachments && opt.attachments.length > 0}>
                  <MediaGallery attachments={opt.attachments!} compact />
                </Show>
              </button>
            )}
          </For>
        </div>
      </Show>

      <Show when={r.type === 'confirmation'}>
        <div class="flex gap-2">
          <button
            onClick={() => props.onRespond(r.id, { confirmed: true })}
            class="btn btn-primary btn-sm"
          >
            Approve
          </button>
          <button
            onClick={() => props.onRespond(r.id, { confirmed: false })}
            class="btn btn-secondary btn-sm"
          >
            Reject
          </button>
        </div>
      </Show>

      <Show when={r.type === 'information'}>
        <button onClick={() => props.onDismiss(r.id)} class="btn btn-primary btn-sm">
          Acknowledge
        </button>
      </Show>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

export function FeedbackInbox(props: FeedbackInboxProps): JSX.Element {
  const [isOpen, setIsOpen] = createSignal(false);
  const count = () => props.requests.length;

  return (
    <div class="relative" data-testid="feedback-inbox">
      {/* Bell icon with badge */}
      <button
        onClick={() => setIsOpen(v => !v)}
        class={`relative flex items-center justify-center w-8 h-8 rounded cursor-pointer transition-colors ${
          isOpen()
            ? 'bg-surface-hover text-primary'
            : 'text-secondary hover:text-primary hover:bg-surface-hover'
        }`}
        title={count() > 0 ? `${count()} open questions` : 'No open questions'}
        aria-label="Questions inbox"
        data-testid="feedback-inbox-trigger"
      >
        {/* Bell SVG */}
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M15 17h5l-1.405-1.405A2.032 2.032 0 0118 14.158V11a6.002 6.002 0 00-4-5.659V5a2 2 0 10-4 0v.341C7.67 6.165 6 8.388 6 11v3.159c0 .538-.214 1.055-.595 1.436L4 17h5m6 0v1a3 3 0 11-6 0v-1m6 0H9"
          />
        </svg>

        {/* Counter badge */}
        <Show when={count() > 0}>
          <span class="absolute -right-0.5 -top-0.5 flex h-4 min-w-[16px] items-center justify-center rounded-full bg-brand px-1 text-[11px] font-semibold leading-none text-inverse">
            {count()}
          </span>
        </Show>
      </button>

      {/* Dropdown panel */}
      <Show when={isOpen()}>
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} />
        <div
          class="popup-surface absolute top-full right-0 mt-1 z-50 w-96 max-h-[500px] overflow-hidden flex flex-col"
          data-testid="feedback-inbox-panel"
        >
          {/* Header */}
          <div class="flex flex-shrink-0 items-center justify-between border-b border-bdr-subtle px-3 py-2">
            <span class="text-xs font-semibold text-heading">Questions</span>
            <span class="text-xs text-secondary">{count()} open</span>
          </div>

          {/* Request list */}
          <div class="overflow-y-auto flex-1">
            <Show
              when={count() > 0}
              fallback={
                <div class="flex items-center justify-center py-8 text-xs text-secondary">
                  No open questions
                </div>
              }
            >
              <For each={props.requests}>
                {req => (
                  <FeedbackItem
                    request={req}
                    onRespond={props.onRespond}
                    onDismiss={props.onDismiss}
                  />
                )}
              </For>
            </Show>
          </div>
        </div>
      </Show>
    </div>
  );
}

export default FeedbackInbox;

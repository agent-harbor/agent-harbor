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
                class="text-[9px] text-muted hover:text-primary cursor-pointer disabled:opacity-30"
              >
                ← prev
              </button>
              <span class="text-[8px] text-muted">
                {carouselIdx() + 1} / {props.attachments.length}
              </span>
              <button
                onClick={() => setCarouselIdx(i => Math.min(props.attachments.length - 1, i + 1))}
                disabled={carouselIdx() === props.attachments.length - 1}
                class="text-[9px] text-muted hover:text-primary cursor-pointer disabled:opacity-30"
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
          class="rounded border border-white/[0.06] object-contain"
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
          class="rounded border border-white/[0.06]"
          style={{ 'max-width': '100%', 'max-height': `${h()}px` }}
        />
      </Show>
      <Show when={a.type === 'url'}>
        <iframe
          src={a.src}
          class="rounded border border-white/[0.06] bg-white"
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
        <span class="text-[8px] text-muted block mt-0.5">{a.caption}</span>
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
    <div class="px-3 py-2.5 border-b border-white/[0.04] hover:bg-surface-hover/20 transition-colors">
      {/* Context */}
      <div class="flex items-center gap-1.5 mb-1.5">
        <span class="w-1.5 h-1.5 rounded-full bg-cyan-400 animate-pulse flex-shrink-0" />
        <span class="text-[9px] text-muted truncate">{r.taskName}</span>
        <span class="text-[9px] text-muted">·</span>
        <span class="text-[9px] text-muted truncate">{r.sessionName}</span>
      </div>

      {/* Question */}
      <p class="text-[11px] text-primary leading-relaxed mb-2">{r.question}</p>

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
            placeholder="Type your answer..."
            class="flex-1 text-[10px] bg-transparent border border-white/[0.08] rounded px-2 py-1 text-primary placeholder-muted outline-none focus:border-cyan-500/30"
          />
          <button
            onClick={submit}
            disabled={!text().trim()}
            class="text-[9px] px-2 py-1 rounded bg-cyan-500/20 text-cyan-400 cursor-pointer hover:bg-cyan-500/30 disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
          >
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
                class={`w-full text-left text-[10px] px-2 py-1.5 rounded border cursor-pointer transition-colors ${
                  selectedOption() === opt.id
                    ? 'border-cyan-500/30 bg-cyan-500/10 text-cyan-300'
                    : 'border-white/[0.06] text-secondary hover:bg-surface-hover/30'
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
            class="text-[9px] px-3 py-1 rounded bg-green-500/20 text-green-400 cursor-pointer hover:bg-green-500/30 transition-colors"
          >
            Approve
          </button>
          <button
            onClick={() => props.onRespond(r.id, { confirmed: false })}
            class="text-[9px] px-3 py-1 rounded bg-red-500/20 text-red-400 cursor-pointer hover:bg-red-500/30 transition-colors"
          >
            Reject
          </button>
        </div>
      </Show>

      <Show when={r.type === 'information'}>
        <button
          onClick={() => props.onDismiss(r.id)}
          class="text-[9px] px-3 py-1 rounded bg-surface-hover text-muted cursor-pointer hover:text-primary transition-colors"
        >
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
            : 'text-muted hover:text-primary hover:bg-surface-hover/50'
        }`}
        title={count() > 0 ? `${count()} pending feedback` : 'No pending feedback'}
        aria-label="Feedback inbox"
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
          <span class="absolute -top-0.5 -right-0.5 flex items-center justify-center min-w-[16px] h-4 px-1 rounded-full bg-cyan-500 text-[8px] font-bold text-surface-page">
            {count()}
          </span>
        </Show>
      </button>

      {/* Dropdown panel */}
      <Show when={isOpen()}>
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} />
        <div
          class="absolute top-full right-0 mt-1 z-50 w-96 max-h-[500px] bg-surface-page border border-default rounded-lg shadow-lg shadow-black/50 overflow-hidden flex flex-col"
          data-testid="feedback-inbox-panel"
        >
          {/* Header */}
          <div class="px-3 py-2 border-b border-white/[0.06] flex items-center justify-between flex-shrink-0">
            <span class="text-[10px] font-bold uppercase tracking-wider text-muted">
              Feedback Requests
            </span>
            <span class="text-[10px] text-muted">{count()} pending</span>
          </div>

          {/* Request list */}
          <div class="overflow-y-auto flex-1">
            <Show
              when={count() > 0}
              fallback={
                <div class="flex items-center justify-center py-8 text-[11px] text-muted">
                  No pending feedback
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

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InputRequiredModal — Focused modal for addressing tasks that need user input.
 *
 * Like a mail inbox: shows one task at a time with next/prev navigation.
 * Two urgency levels: blocked (agent stopped) and feedback (agent still working).
 * Auto-advances after answering. Voice input auto-enabled.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import type { FeedbackRequest } from './FeedbackInbox';

// =============================================================================
// Types
// =============================================================================

export type InputUrgency = 'blocked' | 'feedback';

export interface InputRequiredItem {
  /** The feedback request */
  request: FeedbackRequest;
  /** Urgency level */
  urgency: InputUrgency;
  /** Recent activity events for context (last ~10) */
  recentActivity: Array<{
    type: string;
    summary: string;
    timestamp: string;
  }>;
}

export interface InputRequiredModalProps {
  /** All items requiring input, sorted by urgency */
  items: InputRequiredItem[];
  /** Index of the initially focused item */
  initialIndex?: number;
  /** Called when user responds to a feedback request */
  onRespond: (
    requestId: string,
    response: { text?: string; selectedOptionId?: string; confirmed?: boolean },
  ) => void;
  /** Called when user dismisses */
  onDismiss: (requestId: string) => void;
  /** Called when modal is closed */
  onClose: () => void;
  /** Called to navigate to full task details */
  onViewDetails: (taskId: string) => void;
  /** Whether voice input is active */
  isListening?: boolean;
}

// =============================================================================
// Component
// =============================================================================

export function InputRequiredModal(props: InputRequiredModalProps): JSX.Element {
  const [currentIdx, setCurrentIdx] = createSignal(props.initialIndex ?? 0);
  const [textInput, setTextInput] = createSignal('');
  const [selectedOption, setSelectedOption] = createSignal<string | null>(null);

  const current = () => props.items[currentIdx()];
  const total = () => props.items.length;
  const hasPrev = () => currentIdx() > 0;
  const hasNext = () => currentIdx() < total() - 1;

  function advance() {
    if (hasNext()) {
      setCurrentIdx(i => i + 1);
      setTextInput('');
      setSelectedOption(null);
    } else {
      props.onClose();
    }
  }

  function respond() {
    const item = current();
    if (!item) return;
    const r = item.request;

    if (r.type === 'question' && textInput().trim()) {
      props.onRespond(r.id, { text: textInput().trim() });
      advance();
    } else if (r.type === 'options' && selectedOption()) {
      props.onRespond(r.id, { selectedOptionId: selectedOption()! });
      advance();
    }
  }

  function respondConfirmation(confirmed: boolean) {
    const item = current();
    if (!item) return;
    props.onRespond(item.request.id, { confirmed });
    advance();
  }

  function dismiss() {
    const item = current();
    if (!item) return;
    props.onDismiss(item.request.id);
    advance();
  }

  return (
    <Show when={current()}>
      <div
        class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
        data-testid="input-required-modal"
      >
        <div class="w-full max-w-2xl max-h-[90vh] sm:max-h-[85vh] bg-surface-page border border-default rounded-xl shadow-2xl shadow-black/50 flex flex-col overflow-hidden">
          {/* Header — two rows on mobile, one on desktop */}
          <div class="px-4 sm:px-5 py-2.5 border-b border-default">
            <div class="flex items-center justify-between">
              <div class="flex items-center gap-2 min-w-0">
                <span
                  class={`w-2 h-2 rounded-full flex-shrink-0 ${
                    current()!.urgency === 'blocked' ? 'bg-amber-400 animate-pulse' : 'bg-cyan-400'
                  }`}
                />
                <span class="text-sm font-medium text-primary truncate">
                  {current()!.request.taskName}
                </span>
                <span class="text-[10px] text-muted hidden sm:inline">
                  {current()!.request.sessionName}
                </span>
              </div>
              <button
                onClick={props.onClose}
                class="text-muted hover:text-primary cursor-pointer ml-2 flex-shrink-0 p-1"
              >
                ✕
              </button>
            </div>
            <div class="flex items-center gap-2 mt-1">
              <Show when={props.isListening}>
                <span class="flex items-center gap-1 text-[9px] text-cyan-400">
                  <span class="w-1.5 h-1.5 rounded-full bg-red-400 animate-pulse" />
                  Listening
                </span>
              </Show>
              <span class="text-[10px] text-muted">
                {currentIdx() + 1} of {total()}
              </span>
              <button
                onClick={() => {
                  setCurrentIdx(i => i - 1);
                  setTextInput('');
                  setSelectedOption(null);
                }}
                disabled={!hasPrev()}
                class="text-[10px] text-muted hover:text-primary disabled:opacity-30 cursor-pointer"
              >
                ← Prev
              </button>
              <button
                onClick={() => {
                  setCurrentIdx(i => i + 1);
                  setTextInput('');
                  setSelectedOption(null);
                }}
                disabled={!hasNext()}
                class="text-[10px] text-muted hover:text-primary disabled:opacity-30 cursor-pointer"
              >
                Next →
              </button>
            </div>
          </div>

          {/* Urgency banner for blocked tasks */}
          <Show when={current()!.urgency === 'blocked'}>
            <div class="px-5 py-2 bg-amber-500/10 border-b border-amber-500/20 text-xs text-amber-400 font-medium">
              ⚠ Agent has stopped and is waiting for your input
            </div>
          </Show>

          {/* Content area */}
          <div class="flex-1 overflow-y-auto">
            <div class="flex flex-col lg:flex-row">
              {/* Left: Recent activity context */}
              <div class="lg:w-64 flex-shrink-0 border-b lg:border-b-0 lg:border-r border-white/[0.06] p-4">
                <div class="text-[9px] font-bold uppercase tracking-wider text-muted mb-2">
                  Recent Activity
                </div>
                <div class="space-y-1.5">
                  <For each={current()!.recentActivity}>
                    {event => (
                      <div class="text-[10px]">
                        <span class="text-muted">{event.timestamp}</span>
                        <span class="text-secondary ml-1">{event.summary}</span>
                      </div>
                    )}
                  </For>
                </div>
                <button
                  onClick={() => props.onViewDetails(current()!.request.taskId)}
                  class="mt-3 text-[10px] text-cyan-400 hover:text-cyan-300 cursor-pointer"
                >
                  View full task details →
                </button>
              </div>

              {/* Right: Question + Response */}
              <div class="flex-1 p-5">
                {/* Question */}
                <p class="text-sm text-primary leading-relaxed mb-4">
                  {current()!.request.question}
                </p>

                {/* Question attachments */}
                <Show
                  when={
                    current()!.request.attachments && current()!.request.attachments!.length > 0
                  }
                >
                  <div class="mb-4 flex gap-2 overflow-x-auto">
                    <For each={current()!.request.attachments}>
                      {att => (
                        <Show when={att.type === 'image'}>
                          <img
                            src={att.src}
                            alt={att.caption ?? ''}
                            class="rounded border border-white/[0.06] object-contain"
                            style={{ 'max-height': `${att.height ?? 200}px` }}
                          />
                        </Show>
                      )}
                    </For>
                  </div>
                </Show>

                {/* Response form */}
                <Show when={current()!.request.type === 'question'}>
                  <div class="space-y-2">
                    <textarea
                      value={textInput()}
                      onInput={e => setTextInput(e.currentTarget.value)}
                      placeholder="Type your answer..."
                      rows={3}
                      class="w-full text-sm bg-transparent border border-white/[0.1] rounded-lg px-3 py-2 text-primary placeholder-muted outline-none focus:border-cyan-500/30 resize-none"
                    />
                    <div class="flex justify-end gap-2">
                      <button
                        onClick={dismiss}
                        class="text-xs text-muted hover:text-primary cursor-pointer px-3 py-1.5 rounded"
                      >
                        Skip
                      </button>
                      <button
                        onClick={respond}
                        disabled={!textInput().trim()}
                        class="text-xs px-4 py-1.5 rounded bg-cyan-500/20 text-cyan-400 cursor-pointer hover:bg-cyan-500/30 disabled:opacity-30 disabled:cursor-not-allowed"
                      >
                        Send
                      </button>
                    </div>
                  </div>
                </Show>

                <Show when={current()!.request.type === 'options' && current()!.request.options}>
                  <div class="space-y-2">
                    <For each={current()!.request.options}>
                      {opt => (
                        <button
                          onClick={() => {
                            setSelectedOption(opt.id);
                            props.onRespond(current()!.request.id, { selectedOptionId: opt.id });
                            advance();
                          }}
                          class="w-full text-left text-sm px-4 py-3 rounded-lg border cursor-pointer transition-colors border-white/[0.06] text-secondary hover:bg-surface-hover/30 hover:text-primary"
                        >
                          {opt.label}
                          <Show when={opt.attachments && opt.attachments.length > 0}>
                            <div class="mt-2 flex gap-2">
                              <For each={opt.attachments}>
                                {att => (
                                  <Show when={att.type === 'image'}>
                                    <img
                                      src={att.src}
                                      alt={att.caption ?? ''}
                                      class="rounded border border-white/[0.06]"
                                      style={{ 'max-height': '120px' }}
                                    />
                                  </Show>
                                )}
                              </For>
                            </div>
                          </Show>
                        </button>
                      )}
                    </For>
                  </div>
                </Show>

                <Show when={current()!.request.type === 'confirmation'}>
                  <div class="flex gap-3 mt-2">
                    <button
                      onClick={() => respondConfirmation(true)}
                      class="flex-1 text-sm px-4 py-2.5 rounded-lg bg-green-500/15 text-green-400 cursor-pointer hover:bg-green-500/25 transition-colors border border-green-500/20"
                    >
                      Approve
                    </button>
                    <button
                      onClick={() => respondConfirmation(false)}
                      class="flex-1 text-sm px-4 py-2.5 rounded-lg bg-red-500/15 text-red-400 cursor-pointer hover:bg-red-500/25 transition-colors border border-red-500/20"
                    >
                      Reject
                    </button>
                  </div>
                </Show>

                <Show when={current()!.request.type === 'information'}>
                  <button
                    onClick={dismiss}
                    class="text-sm px-4 py-2 rounded-lg bg-surface-hover text-primary cursor-pointer hover:bg-surface-hover/80 transition-colors"
                  >
                    Acknowledge
                  </button>
                </Show>
              </div>
            </div>
          </div>

          {/* Progress dots */}
          <Show when={total() > 1}>
            <div class="flex items-center justify-center gap-1 py-2 border-t border-white/[0.04]">
              <For each={props.items}>
                {(item, idx) => (
                  <button
                    onClick={() => {
                      setCurrentIdx(idx());
                      setTextInput('');
                      setSelectedOption(null);
                    }}
                    class={`w-2 h-2 rounded-full cursor-pointer transition-colors ${
                      idx() === currentIdx()
                        ? item.urgency === 'blocked'
                          ? 'bg-amber-400'
                          : 'bg-cyan-400'
                        : item.urgency === 'blocked'
                          ? 'bg-amber-400/30'
                          : 'bg-gray-600'
                    }`}
                    title={item.request.taskName}
                  />
                )}
              </For>
            </div>
          </Show>
        </div>
      </div>
    </Show>
  );
}

export default InputRequiredModal;

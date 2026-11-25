/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentQuestionCard -- Inline, answerable card for a blocking `agentQuestion`.
 *
 * Agent-Question-Automation M6. Renders `SessionEvent::AgentQuestion` as an
 * inline activity card that is **visually distinct** from an async feedback
 * card because the agent is STOPPED (blocked amber/red treatment), and presents
 * the per-kind controls:
 *
 * - `single_choice`  → radio buttons
 * - `multi_choice`   → checkboxes
 * - `free_form`      → free-text
 * - `confirmation`   → approve / reject
 *
 * On submit it shapes the answer per kind and hands it to `onSubmit`, which the
 * host wires to `ApiClient.answerQuestion(sessionId, request, answer)` — the
 * answer is delivered via `Session::deliver`, resolving the held permission RPC
 * so the agent unblocks and continues. See
 * `specs/Agent-Question-Automation.md` §"Human Fallback".
 */

import {
  createComputed,
  createSignal,
  createUniqueId,
  onCleanup,
  For,
  Show,
  type JSX,
} from 'solid-js';

import type {
  AgentQuestionAnswer,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
} from '@agent-harbor/rest-client';
import { ActivityCard } from '../ActivityCard.js';

// =============================================================================
// Types
// =============================================================================

export interface AgentQuestionCardProps {
  /** The originating request id (answer-submission target). */
  request: string;
  /** The question kind, selecting the controls rendered. */
  kind: SessionAgentQuestionKind;
  /** The question text shown to the user. */
  prompt: string;
  /** The selectable options (for choice kinds). */
  options?: SessionAgentQuestionOption[];
  /** Timestamp string for display. */
  timestamp: string;
  /** Whether the card is dimmed (after fork point). */
  isDimmed?: boolean;
  /** Whether the question is resolved (answered, withdrawn, or session ended). */
  answered?: boolean;
  /** Confirmed answer, when known (a focused radio is not evidence of an answer). */
  answer?: AgentQuestionAnswer;
  /** Transport acknowledged this answer; agent confirmation is still pending. */
  submittedAnswer?: AgentQuestionAnswer;
  /**
   * Called with the per-kind answer payload on submit. The host delivers it via
   * `ApiClient.answerQuestion`. Resolution is supplied separately after the
   * agent confirms that it continued.
   */
  onSubmit?: (answer: AgentQuestionAnswer) => void | Promise<void>;
}

// =============================================================================
// Helpers
// =============================================================================

/** Stable answer key for an option (id when present, else label). */
function optionKey(option: SessionAgentQuestionOption): string {
  return option.id ?? option.label;
}

// =============================================================================
// Component
// =============================================================================

export function AgentQuestionCard(props: AgentQuestionCardProps): JSX.Element {
  const promptId = createUniqueId();
  let card: HTMLDivElement | undefined;
  // Keep keyboard position when controls disappear, including when the timeline
  // replaces the entire card object during lifecycle reconciliation.
  createComputed(() => {
    if (props.answered && card?.contains(document.activeElement)) card.focus();
  });
  onCleanup(() => {
    if (!card?.contains(document.activeElement)) return;
    const request = props.request;
    queueMicrotask(() => {
      const replacement = [
        ...document.querySelectorAll<HTMLElement>('[data-question-request]'),
      ].find(element => element.dataset['questionRequest'] === request);
      replacement?.focus();
    });
  });
  const [submittedAnswer, setSubmittedAnswer] = createSignal<AgentQuestionAnswer>();
  const chosen = (option: SessionAgentQuestionOption) => {
    const answer = props.answer;
    return answer && 'optionIds' in answer && answer.optionIds.includes(optionKey(option));
  };
  /** The confirmed answer in words, when the options do not already show it. */
  const answerSummary = (): string | undefined => {
    const answer = props.answer;
    if (!answer) return undefined;
    if ('text' in answer) return `Answered: ${answer.text}`;
    if ('confirm' in answer) return answer.confirm ? 'Approved.' : 'Rejected.';
    return 'Answered.';
  };
  const [submitError, setSubmitError] = createSignal<string | null>(null);
  const [submitting, setSubmitting] = createSignal(false);
  const [text, setText] = createSignal('');
  const [single, setSingle] = createSignal<string | undefined>(undefined);
  const [multi, setMulti] = createSignal<Set<string>>(new Set());

  const options = () => props.options ?? [];
  const isChoice = () => props.kind === 'single_choice' || props.kind === 'multi_choice';

  const canSubmit = (): boolean => {
    if (props.answered || !props.onSubmit || submitting()) return false;
    switch (props.kind) {
      case 'free_form':
        return text().trim().length > 0;
      case 'single_choice':
        return single() !== undefined;
      case 'multi_choice':
        return multi().size > 0;
      case 'confirmation':
        return true;
    }
  };

  const submit = async (answer: AgentQuestionAnswer) => {
    if (props.answered || !props.onSubmit || submitting()) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await props.onSubmit(answer);
      setSubmittedAnswer(answer);
    } catch (error) {
      setSubmitError(error instanceof Error ? error.message : 'Failed to submit answer');
    } finally {
      setSubmitting(false);
    }
  };

  const handleTextSubmit = () => {
    if (!canSubmit()) return;
    submit({ text: text().trim() });
  };

  const handleSingleSubmit = () => {
    const id = single();
    if (id === undefined) return;
    submit({ optionIds: [id] });
  };

  const handleMultiSubmit = () => {
    if (multi().size === 0) return;
    submit({ optionIds: [...multi()] });
  };

  const toggleMulti = (key: string) => {
    setMulti(prev => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const handleCopy = () => {
    void navigator.clipboard.writeText(props.prompt);
  };

  return (
    <ActivityCard
      type="agent-question"
      title={props.answered ? 'Resolved' : 'Pending'}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div
        ref={card}
        tabIndex={-1}
        aria-labelledby={promptId}
        data-question-request={props.request}
        data-testid="agent-question-card"
        data-question-kind={props.kind}
      >
        <Show when={!props.answered}>
          {/* Blocked banner — the agent is STOPPED (distinct from async feedback) */}
          <div
            class="flex items-center gap-2 px-3 py-2 mb-3 rounded-lg bg-question-bg border border-question-border"
            data-testid="agent-question-blocked-banner"
          >
            <span class="h-2 w-2 rounded-full bg-status-waiting animate-pulse" aria-hidden="true" />
            <span class="text-xs text-question-fg font-medium">
              {props.onSubmit
                ? 'Agent has stopped and is waiting for your answer'
                : 'Agent is waiting for an answer'}
            </span>
          </div>
        </Show>

        <Show when={(props.submittedAnswer ?? submittedAnswer()) && !props.answered}>
          <p role="status">Answer sent; waiting for the agent to continue.</p>
        </Show>
        <Show when={submitError()}>
          <p role="alert">{submitError()}</p>
        </Show>

        {/* Prompt: boxed while it asks; resolved, plain text in the card's one frame. */}
        <div
          id={promptId}
          class={
            props.answered
              ? 'mb-2'
              : 'px-4 py-3 rounded-lg mb-3 border bg-question-bg border-question-border'
          }
          data-testid="agent-question-prompt"
        >
          <p class="text-sm text-primary whitespace-pre-wrap break-words">{props.prompt}</p>
        </div>

        {/* Read-only options: the chosen one checked and marked, the others muted. */}
        <Show when={props.answered || !props.onSubmit}>
          <ul aria-labelledby={promptId} class="mb-2 space-y-1 text-sm">
            <For each={options()}>
              {option => (
                <li
                  class={`flex items-center gap-2 rounded-lg border px-3 py-1.5 ${
                    chosen(option)
                      ? 'border-bdr-interactive text-primary'
                      : 'border-transparent text-secondary'
                  }`}
                  data-chosen={chosen(option) ? '' : undefined}
                >
                  <span
                    class={`flex size-4 flex-none items-center justify-center ${
                      props.kind === 'multi_choice' ? 'rounded' : 'rounded-full'
                    } ${
                      chosen(option)
                        ? 'bg-status-success text-inverse'
                        : 'border border-bdr-interactive'
                    }`}
                    aria-hidden="true"
                  >
                    <Show when={chosen(option)}>
                      <svg
                        class="size-3"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        stroke-width="3"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                      >
                        <path d="M20 6 9 17l-5-5" />
                      </svg>
                    </Show>
                  </span>
                  <span class="min-w-0 break-words">{option.label}</span>
                  <Show when={chosen(option)}>
                    <span class="sr-only"> — </span>
                    <span class="flex-none rounded bg-status-success-bg px-1.5 text-[11px] font-medium leading-4 text-status-success-text">
                      Chosen
                    </span>
                  </Show>
                </li>
              )}
            </For>
          </ul>
        </Show>

        {/* Resolved: one quiet line (the answer, or that none is awaited any more). */}
        <Show when={props.answered}>
          <p class="text-xs text-secondary" data-testid="agent-question-answered">
            {answerSummary() ?? 'No longer waiting for an answer.'}
          </p>
        </Show>

        {/* Controls are available only while pending and writable. */}
        <Show when={!props.answered && props.onSubmit}>
          {/* single_choice → radio */}
          <Show when={props.kind === 'single_choice'}>
            <div
              class="space-y-2 mb-3"
              data-testid="agent-question-single-choice"
              role="radiogroup"
              aria-labelledby={promptId}
            >
              <For each={options()}>
                {option => {
                  const key = optionKey(option);
                  return (
                    <button
                      type="button"
                      role="radio"
                      aria-checked={single() === key}
                      class={`
                        w-full text-left px-3 py-2 rounded-lg text-sm border transition-all duration-base
                        cursor-pointer
                        ${
                          single() === key
                            ? 'bg-question-bg-open border-question-edge text-question-fg'
                            : 'bg-surface-hover border-bdr text-secondary hover:border-question-border hover:text-primary'
                        }
                      `}
                      onClick={() => setSingle(key)}
                      data-testid="agent-question-radio"
                      data-option-key={key}
                    >
                      <span class="flex items-center gap-2">
                        <span
                          class={`w-4 h-4 rounded-full border-2 flex items-center justify-center flex-shrink-0 ${
                            single() === key ? 'border-question-edge' : 'border-bdr-interactive'
                          }`}
                        >
                          <Show when={single() === key}>
                            <span class="w-2 h-2 rounded-full bg-question-edge" />
                          </Show>
                        </span>
                        {option.label}
                      </span>
                    </button>
                  );
                }}
              </For>
              <div class="flex justify-end">
                <SubmitButton
                  disabled={!canSubmit()}
                  onClick={handleSingleSubmit}
                  testid="agent-question-submit"
                />
              </div>
            </div>
          </Show>

          {/* multi_choice → checkboxes */}
          <Show when={props.kind === 'multi_choice'}>
            <div class="space-y-2 mb-3" data-testid="agent-question-multi-choice">
              <For each={options()}>
                {option => {
                  const key = optionKey(option);
                  return (
                    <button
                      type="button"
                      role="checkbox"
                      aria-checked={multi().has(key)}
                      class={`
                        w-full text-left px-3 py-2 rounded-lg text-sm border transition-all duration-base
                        cursor-pointer
                        ${
                          multi().has(key)
                            ? 'bg-question-bg-open border-question-edge text-question-fg'
                            : 'bg-surface-hover border-bdr text-secondary hover:border-question-border hover:text-primary'
                        }
                      `}
                      onClick={() => toggleMulti(key)}
                      data-testid="agent-question-checkbox"
                      data-option-key={key}
                    >
                      <span class="flex items-center gap-2">
                        <span
                          class={`w-4 h-4 rounded border-2 flex items-center justify-center flex-shrink-0 ${
                            multi().has(key)
                              ? 'border-question-edge bg-question-chip-bg'
                              : 'border-bdr-interactive'
                          }`}
                        >
                          <Show when={multi().has(key)}>
                            <span class="text-question-fg text-[10px]">✓</span>
                          </Show>
                        </span>
                        {option.label}
                      </span>
                    </button>
                  );
                }}
              </For>
              <div class="flex justify-end">
                <SubmitButton
                  disabled={!canSubmit()}
                  onClick={handleMultiSubmit}
                  testid="agent-question-submit"
                />
              </div>
            </div>
          </Show>

          {/* free_form → text */}
          <Show when={props.kind === 'free_form'}>
            <div class="mb-1" data-testid="agent-question-free-form">
              <textarea
                aria-labelledby={promptId}
                class="w-full px-3 py-2 rounded-lg text-sm bg-surface-hover border border-bdr text-primary placeholder-muted focus:border-question-edge focus:ring-1 focus:ring-question-border focus:outline-none resize-y min-h-[60px] font-sans"
                placeholder="Type your answer..."
                value={text()}
                onInput={e => setText(e.currentTarget.value)}
                data-testid="agent-question-text-input"
              />
              <div class="flex justify-end mt-2">
                <SubmitButton
                  disabled={!canSubmit()}
                  onClick={handleTextSubmit}
                  testid="agent-question-submit"
                />
              </div>
            </div>
          </Show>

          {/* confirmation → approve / reject */}
          <Show when={props.kind === 'confirmation'}>
            <div class="flex gap-3" data-testid="agent-question-confirmation">
              <button
                type="button"
                class="flex-1 text-sm px-4 py-2.5 rounded-lg bg-status-success/15 text-status-success cursor-pointer hover:bg-status-success/25 transition-colors border border-status-success/20"
                onClick={() => submit({ confirm: true })}
                data-testid="agent-question-approve"
              >
                Approve
              </button>
              <button
                type="button"
                class="flex-1 text-sm px-4 py-2.5 rounded-lg bg-status-error/15 text-status-error cursor-pointer hover:bg-status-error/25 transition-colors border border-status-error/20"
                onClick={() => submit({ confirm: false })}
                data-testid="agent-question-reject"
              >
                Reject
              </button>
            </div>
          </Show>
        </Show>

        {/* Guard against unused warning for isChoice in some build modes */}
        <Show when={isChoice() && options().length === 0}>
          <p class="text-xs text-muted italic mt-2">No options were provided for this question.</p>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Sub-component
// =============================================================================

function SubmitButton(props: {
  disabled: boolean;
  onClick: () => void | Promise<void>;
  testid: string;
}): JSX.Element {
  return (
    <button
      type="button"
      class={`
        px-4 py-1.5 rounded-lg text-sm font-medium transition-all duration-base
        ${
          props.disabled
            ? 'bg-surface-hover text-muted border border-bdr cursor-not-allowed'
            : 'bg-question-chip-bg text-question-fg border border-question-border hover:bg-status-waiting/30 hover:border-question-edge cursor-pointer'
        }
      `}
      disabled={props.disabled}
      onClick={props.onClick}
      data-testid={props.testid}
    >
      Submit Answer
    </button>
  );
}

export default AgentQuestionCard;

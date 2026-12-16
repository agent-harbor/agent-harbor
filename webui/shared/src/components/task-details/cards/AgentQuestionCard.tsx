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
 * It is the one prompt card (AQA-AREQ4): a question, a permission gate, a
 * safety prompt, and any other prompt a terminal agent shows, drawn from the
 * one `agent_question` shape (webui/shared/src/lib/agent-prompt.ts). Options
 * keep the agent's order and wording, with their descriptions, previews and
 * keys; a free-text option takes typed text; a guarded prompt shows the exact
 * command and offers the agent's own options instead of Approve / Reject. A
 * safety prompt's approving option takes a second, deliberate action that shows
 * the command again, and focus never lands on it by itself.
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
  onMount,
  For,
  Show,
  type JSX,
} from 'solid-js';

import type {
  AgentPromptAutoAnswer,
  AgentPromptDanger,
  AgentPromptKind,
  AgentQuestionAnswer,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
} from '@agent-harbor/rest-client';
import { format, t } from '../../../l10n';
import { ActivityCard } from '../ActivityCard.js';
import { ComposerTextarea } from '../../common/ComposerTextarea.js';
import { approvalActionLabel, rejectLabel } from './card-labels.js';
import { CommandLine } from './CommandLine.js';
import {
  dangerReason,
  guardedCommand,
  optionApproves,
  optionKey,
  previewOption,
  promptKindOf,
  promptText,
  refusalClosesPrompt,
} from '../../../lib/agent-prompt.js';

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
  /** Which prompt this is (AQA-AREQ4); read from the request and options when absent. */
  promptKind?: AgentPromptKind;
  /** The agent's own heading (header chip, dialog title). */
  title?: string;
  /** The agent's text between its heading and the question. */
  detail?: string;
  /** The exact command a permission or safety prompt guards. */
  command?: string;
  /** The danger a safety prompt names. */
  danger?: AgentPromptDanger;
  /** When the agent answers by itself, and with which option. */
  autoAnswer?: AgentPromptAutoAnswer;
  /** The question's place in a questionnaire (1-based). */
  step?: { index: number; count: number };
  /**
   * Called with the per-kind answer payload on submit. The host delivers it via
   * `ApiClient.answerQuestion`. Resolution is supplied separately after the
   * agent confirms that it continued.
   */
  onSubmit?: (answer: AgentQuestionAnswer) => void | Promise<void>;
}

// =============================================================================
// Labels
// =============================================================================

/** "Answered: <text>", the resolved card's line for a typed answer. */
function answeredWith(answer: string): string {
  return format(t({ comment: 'answer: the text the person answered with' })`Answered: ${answer}`);
}

/** An option key's tooltip: the key the terminal agent takes for it. */
function terminalKeyTitle(key: string): string {
  return format(
    t({
      comment: 'key: the key the option has in the terminal agent, e.g. y or 1',
    })`In the terminal: ${key}`,
  );
}

/** The answer field's placeholder. */
const answerPlaceholder = (): string => format(t`Type your answer...`);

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
    if ('optionIds' in answer) {
      return answer.text ? answeredWith(answer.text) : format(t`Answered.`);
    }
    if ('text' in answer) return answeredWith(answer.text);
    if ('confirm' in answer) return answer.confirm ? format(t`Approved.`) : format(t`Rejected.`);
    return format(t`Answered.`);
  };
  const [submitError, setSubmitError] = createSignal<string | null>(null);
  const [submitting, setSubmitting] = createSignal(false);
  const [text, setText] = createSignal('');
  const [single, setSingle] = createSignal<string | undefined>(undefined);
  const [multi, setMulti] = createSignal<Set<string>>(new Set());

  const options = () => props.options ?? [];
  const isChoice = () => props.kind === 'single_choice' || props.kind === 'multi_choice';
  const promptKind = () => promptKindOf(props);
  /** A refusal after which answering again cannot help closes the input (AQA-AREQ3). */
  const [closed, setClosed] = createSignal(false);
  const open = () => !props.answered && !closed();
  /**
   * A guarded prompt (a permission gate, a safety prompt, a confirmation that
   * carries the agent's own options) is answered by choosing one of its options
   * in one action, the agent's labels in the agent's order.
   */
  const decision = () =>
    options().length > 0 &&
    (promptKind() === 'permission' || promptKind() === 'safety' || props.kind === 'confirmation');
  /** The approving option a person chose on a safety prompt, waiting for the second action. */
  const [armed, setArmed] = createSignal<SessionAgentQuestionOption>();
  const [freeText, setFreeText] = createSignal('');
  const freeTextOption = (key: string | undefined) =>
    key === undefined ? undefined : options().find(o => optionKey(o) === key && o.freeText);
  const chosenFreeText = () =>
    props.kind === 'multi_choice'
      ? options().find(o => o.freeText && multi().has(optionKey(o)))
      : freeTextOption(single());
  const preview = () => previewOption(options(), single());
  const command = () => guardedCommand(props);
  const danger = () => dangerReason(props);
  const autoAnswerLabel = () => {
    const auto = props.autoAnswer;
    if (!auto) return undefined;
    const option = options().find(o => optionKey(o) === auto.optionId);
    const at = new Date(auto.at).toLocaleTimeString();
    const answer = option?.label ?? auto.optionId;
    return format(
      t({
        comment: 'answer: the option the agent will choose, in its own words; at: a time of day',
      })`The agent answers “${answer}” by itself at ${at} unless someone answers first.`,
    );
  };

  const canSubmit = (): boolean => {
    if (!open() || !props.onSubmit || submitting()) return false;
    if (chosenFreeText() && freeText().trim().length === 0) return false;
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
    if (!open() || !props.onSubmit || submitting()) return;
    setSubmitting(true);
    setSubmitError(null);
    try {
      await props.onSubmit(answer);
      setSubmittedAnswer(answer);
    } catch (error) {
      setSubmitError(error instanceof Error ? error.message : format(t`Failed to submit answer`));
      if (refusalClosesPrompt((error as { reason?: string } | null)?.reason)) setClosed(true);
    } finally {
      setSubmitting(false);
    }
  };

  const handleTextSubmit = () => {
    if (!canSubmit()) return;
    submit({ text: text().trim() });
  };

  /** The choice answer, with the typed text of a chosen free-text option. */
  const choiceAnswer = (ids: string[]): AgentQuestionAnswer =>
    chosenFreeText() ? { optionIds: ids, text: freeText().trim() } : { optionIds: ids };

  const handleSingleSubmit = () => {
    const id = single();
    if (id === undefined || !canSubmit()) return;
    submit(choiceAnswer([id]));
  };

  const handleMultiSubmit = () => {
    if (multi().size === 0 || !canSubmit()) return;
    submit(choiceAnswer([...multi()]));
  };

  /** One of a guarded prompt's options: a safety prompt's approving one arms first. */
  const choose = (option: SessionAgentQuestionOption) => {
    if (promptKind() === 'safety' && optionApproves(option, 'safety')) {
      setArmed(option);
      return;
    }
    submit({ optionIds: [optionKey(option)] });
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
      title={
        props.answered
          ? format(t({ ctx: 'question state' })`Resolved`)
          : format(t({ ctx: 'question state' })`Pending`)
      }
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
                ? format(t`Agent has stopped and is waiting for your answer`)
                : format(t`Agent is waiting for an answer`)}
            </span>
          </div>
        </Show>

        <Show when={(props.submittedAnswer ?? submittedAnswer()) && !props.answered}>
          <p role="status">{format(t`Answer sent; waiting for the agent to continue.`)}</p>
        </Show>
        <Show when={submitError()}>
          <p role="alert">{submitError()}</p>
        </Show>

        {/* The agent's own heading and the questionnaire step. */}
        <Show when={props.title || props.step}>
          <div class="mb-2 flex flex-wrap items-center gap-2 text-xs">
            <Show when={props.title}>
              <span
                class="rounded bg-question-chip-bg px-1.5 py-0.5 font-medium text-question-fg"
                dir="auto"
                data-testid="agent-question-title"
              >
                {props.title}
              </span>
            </Show>
            <Show when={props.step}>
              {step => (
                <span class="text-secondary" data-testid="agent-question-step">
                  {(() => {
                    const index = step().index;
                    const count = step().count;
                    return format(
                      t({
                        comment:
                          'index: the question’s place in a questionnaire (1-based); count: its questions',
                      })`Question ${index} of ${count}`,
                    );
                  })()}
                </span>
              )}
            </Show>
          </div>
        </Show>

        {/* A safety prompt names its danger first, in the agent's words. */}
        <Show when={danger()}>
          <p
            class="mb-2 flex items-start gap-2 rounded-lg bg-status-error-bg px-3 py-2 text-sm text-status-error-text"
            data-testid="agent-question-danger"
          >
            <svg
              class="mt-0.5 size-4 flex-none"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              stroke-width="2"
              stroke-linecap="round"
              stroke-linejoin="round"
              aria-hidden="true"
            >
              <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0zM12 9v4M12 17h.01" />
            </svg>
            <span class="min-w-0 break-words" dir="auto">
              {danger()}
            </span>
          </p>
        </Show>

        <Show when={props.detail}>
          <p
            class="mb-2 whitespace-pre-wrap break-words text-xs text-secondary"
            dir="auto"
            data-testid="agent-question-detail"
          >
            {props.detail}
          </p>
        </Show>

        {/* The exact command the prompt guards, drawn as every command is. */}
        <Show when={command()}>
          {cmd => (
            <div class="mb-3" data-testid="agent-question-command">
              <CommandLine command={cmd()} status="skipped" />
            </div>
          )}
        </Show>

        <Show when={autoAnswerLabel() && open()}>
          <p class="mb-2 text-xs text-secondary" data-testid="agent-question-auto-answer">
            {autoAnswerLabel()}
          </p>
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
          <p class="text-sm text-primary whitespace-pre-wrap break-words" dir="auto">
            {promptText(props)}
          </p>
        </div>

        {/* Read-only options: the chosen one checked and marked, the others muted. */}
        <Show when={!open() || !props.onSubmit}>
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
                  <span class="min-w-0 break-words">
                    <OptionText option={option} />
                  </span>
                  <Show when={chosen(option)}>
                    <span class="sr-only"> — </span>
                    <span class="flex-none rounded bg-status-success-bg px-1.5 text-[11px] font-medium leading-4 text-status-success-text">
                      {format(t({ ctx: 'answer option' })`Chosen`)}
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
            {answerSummary() ?? format(t`No longer waiting for an answer.`)}
          </p>
        </Show>

        {/* Controls are available only while pending and writable. */}
        <Show when={open() && props.onSubmit}>
          {/* A guarded prompt: the agent's own options, each one action. */}
          <Show when={decision()}>
            <div class="mb-3 flex flex-wrap gap-2" data-testid="agent-question-decisions">
              <For each={options()}>
                {option => {
                  const approves = () => optionApproves(option, promptKind());
                  return (
                    <button
                      type="button"
                      class={`focus-ring rounded-lg border px-3 py-1.5 text-start text-sm transition-colors duration-base ${
                        approves()
                          ? 'border-bdr bg-surface-hover text-primary hover:border-question-edge'
                          : 'border-bdr bg-surface-hover text-secondary hover:border-question-border hover:text-primary'
                      }`}
                      disabled={submitting() || armed() !== undefined}
                      title={option.key ? terminalKeyTitle(option.key) : undefined}
                      onClick={() => choose(option)}
                      data-testid="agent-question-decision"
                      data-option-key={optionKey(option)}
                      data-approves={approves() ? '' : undefined}
                    >
                      <span dir="auto" data-testid="agent-question-option-label">
                        {option.label}
                      </span>
                      <Show when={option.key}>
                        <kbd
                          class="ms-2 rounded border border-bdr px-1 font-mono text-[11px] text-secondary"
                          aria-hidden="true"
                        >
                          {option.key}
                        </kbd>
                      </Show>
                      <Show when={option.description}>
                        <span class="mt-0.5 block text-xs text-secondary" dir="auto">
                          {option.description}
                        </span>
                      </Show>
                    </button>
                  );
                }}
              </For>
            </div>
            <Show when={armed()}>
              {option => (
                <ApproveConfirm
                  option={option()}
                  command={command()}
                  onCancel={() => setArmed(undefined)}
                  onApprove={() => {
                    const chosenOption = option();
                    setArmed(undefined);
                    submit({ optionIds: [optionKey(chosenOption)] });
                  }}
                />
              )}
            </Show>
          </Show>

          {/* single_choice → radio */}
          <Show when={props.kind === 'single_choice' && !decision()}>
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
                        focus-ring w-full text-start px-3 py-2 rounded-lg text-sm border transition-all duration-base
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
                        <OptionText option={option} />
                      </span>
                    </button>
                  );
                }}
              </For>
              <Show when={preview()?.preview}>
                {text => (
                  <pre
                    class="overflow-x-auto rounded-lg border border-bdr bg-surface-hover px-3 py-2 font-mono text-xs text-primary"
                    dir="ltr"
                    data-testid="agent-question-preview"
                  >
                    {text()}
                  </pre>
                )}
              </Show>
              <FreeTextField
                when={chosenFreeText() !== undefined}
                value={freeText()}
                onInput={setFreeText}
              />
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
          <Show when={props.kind === 'multi_choice' && !decision()}>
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
                        focus-ring w-full text-start px-3 py-2 rounded-lg text-sm border transition-all duration-base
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
                        <OptionText option={option} />
                      </span>
                    </button>
                  );
                }}
              </For>
              <FreeTextField
                when={chosenFreeText() !== undefined}
                value={freeText()}
                onInput={setFreeText}
              />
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
              <ComposerTextarea
                aria-labelledby={promptId}
                class="block w-full px-3 py-2 rounded-lg text-sm bg-surface-hover border border-bdr text-primary placeholder-muted focus:border-question-edge focus-ring focus:outline-none font-sans"
                placeholder={answerPlaceholder()}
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

          {/* confirmation without the agent's options → approve / reject */}
          <Show when={props.kind === 'confirmation' && !decision()}>
            <div class="flex gap-3" data-testid="agent-question-confirmation">
              <button
                type="button"
                class="flex-1 text-sm px-4 py-2.5 rounded-lg bg-status-success/15 text-status-success cursor-pointer hover:bg-status-success/25 transition-colors border border-status-success/20"
                onClick={() => submit({ confirm: true })}
                data-testid="agent-question-approve"
              >
                {approvalActionLabel('approve')}
              </button>
              <button
                type="button"
                class="flex-1 text-sm px-4 py-2.5 rounded-lg bg-status-error/15 text-status-error cursor-pointer hover:bg-status-error/25 transition-colors border border-status-error/20"
                onClick={() => submit({ confirm: false })}
                data-testid="agent-question-reject"
              >
                {rejectLabel()}
              </button>
            </div>
          </Show>
        </Show>

        {/* Guard against unused warning for isChoice in some build modes */}
        <Show when={isChoice() && options().length === 0}>
          <p class="text-xs text-muted italic mt-2">
            {format(t`No options were provided for this question.`)}
          </p>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Sub-components
// =============================================================================

/** An option as the agent wrote it: its label, key, and description. */
function OptionText(props: { option: SessionAgentQuestionOption }): JSX.Element {
  return (
    <span class="min-w-0">
      <span dir="auto" data-testid="agent-question-option-label">
        {props.option.label}
      </span>
      <Show when={props.option.key}>
        <kbd
          class="ms-2 rounded border border-bdr px-1 font-mono text-[11px] text-secondary"
          title={terminalKeyTitle(props.option.key ?? '')}
          aria-hidden="true"
        >
          {props.option.key}
        </kbd>
      </Show>
      <Show when={props.option.description}>
        <span class="mt-0.5 block text-xs text-secondary" dir="auto">
          {props.option.description}
        </span>
      </Show>
    </span>
  );
}

/** The typed text a chosen free-text option takes. */
function FreeTextField(props: {
  when: boolean;
  value: string;
  onInput: (value: string) => void;
}): JSX.Element {
  return (
    <Show when={props.when}>
      <ComposerTextarea
        aria-label={format(t`Your answer`)}
        class="block w-full px-3 py-2 rounded-lg text-sm bg-surface-hover border border-bdr text-primary placeholder-muted focus:border-question-edge focus-ring focus:outline-none font-sans"
        placeholder={answerPlaceholder()}
        value={props.value}
        onInput={e => props.onInput(e.currentTarget.value)}
        data-testid="agent-question-free-text"
      />
    </Show>
  );
}

/**
 * The second, deliberate action that approves a safety prompt: it shows the
 * exact command again, takes focus on "Keep it stopped" (never on the approving
 * button), and approves only on its own button.
 */
function ApproveConfirm(props: {
  option: SessionAgentQuestionOption;
  command: string | undefined;
  onCancel: () => void;
  onApprove: () => void;
}): JSX.Element {
  let keep: HTMLButtonElement | undefined;
  onMount(() => keep?.focus());
  return (
    <div
      class="mb-3 rounded-lg border border-status-error/40 bg-status-error-bg px-3 py-2"
      role="group"
      aria-label={format(t`Approve the dangerous command`)}
      data-testid="agent-question-approve-confirm"
    >
      <p class="mb-2 text-sm text-status-error-text">
        {(() => {
          const answer = props.option.label;
          return format(
            t({
              comment: 'answer: the approving option of a safety prompt, in the agent’s own words',
            })`Answering “${answer}” lets the agent run this command:`,
          );
        })()}
      </p>
      <Show when={props.command}>
        {cmd => (
          <div class="mb-2" data-testid="agent-question-approve-command">
            <CommandLine command={cmd()} status="skipped" />
          </div>
        )}
      </Show>
      <div class="flex flex-wrap justify-end gap-2">
        <button
          ref={keep}
          type="button"
          class="focus-ring rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary transition-colors duration-base hover:border-question-edge"
          onClick={() => props.onCancel()}
        >
          {format(t`Keep it stopped`)}
        </button>
        <button
          type="button"
          class="focus-ring rounded-lg border border-status-error/40 bg-transparent px-3 py-1.5 text-sm font-medium text-status-error-text transition-colors duration-base hover:bg-status-error/15"
          onClick={() => props.onApprove()}
        >
          {(() => {
            const answer = props.option.label;
            return format(
              t({
                comment:
                  'answer: the approving option of a safety prompt, in the agent’s own words',
              })`${answer}, run it`,
            );
          })()}
        </button>
      </div>
    </div>
  );
}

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
      {format(t`Submit Answer`)}
    </button>
  );
}

export default AgentQuestionCard;

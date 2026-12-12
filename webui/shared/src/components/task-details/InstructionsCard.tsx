/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InstructionsCard -- Unified task entry component used across all contexts:
 * task feed (with repo/branch/model selectors), task details (session chat),
 * new task page, and fork points.
 *
 * Features (all optional, controlled by props):
 * - Text area for user input with auto-save indicator
 * - Autocomplete (`autocomplete`: the shared `AutocompleteVM`, whose mode
 *   decides the triggers; the one `AutocompleteMenu` and ghost text)
 * - Enter sends; Ctrl+Enter / ⌘+Enter sends and stays (`onSubmitAndStay`)
 * - ModelsDropdown (the one agent picker) with instance counters
 * - Arena mode toggle
 * - Validation error badges
 * - Spec suggestions panel
 * - LaunchOptionsModal for advanced settings
 * - Fork mode styling
 * - Context usage indicator
 * - GO/STOP button
 * - Remove button (for draft cards)
 */

import { children, createSignal, createUniqueId, Show, For, type JSX } from 'solid-js';

import { format, t } from '../../l10n';
import type { AutocompleteVM } from '../../viewmodel/autocomplete-vm.js';
import { COMPOSER_PROSE, ComposerField } from './ComposerField.js';
import { ModelsDropdown, type ModelEntry } from '../common/ModelsDropdown.js';
import { barIconButtonClass } from './bar-icon-button.js';
import { SaveStatus, type SaveStatusType } from '../task-feed/draft/SaveStatus.js';
import {
  SpecSuggestionsPanel,
  type SpecSuggestionsPanelProps,
} from '../task-feed/draft/SpecSuggestionsPanel.js';
import { LaunchOptionsModal } from '../task-feed/draft/LaunchOptionsModal.js';

// =============================================================================
// Types
// =============================================================================

export type SubmissionState = 'idle' | 'submitting' | 'unconfirmed' | 'confirmed';

export interface InstructionsCardProps {
  /** Enter (or Go): send the instructions. */
  onSubmit: (text: string) => void;
  /**
   * Ctrl+Enter (⌘+Enter on macOS): send and stay, the composer cleared for
   * the next one (WHOME-AREQ10, the new-conversation page's rapid fire).
   * Absent: Ctrl+Enter sends as Enter does.
   */
  onSubmitAndStay?: (text: string) => void;
  /**
   * The composer's autocomplete (WAC-AREQ1): the page's `AutocompleteVM`,
   * whose mode (a new task or a running session) decides what it offers.
   * Absent: no completion.
   */
  autocomplete?: AutocompleteVM;
  /** Callback when stop button is clicked */
  onStop?: () => void;
  /** Whether an agent is currently processing */
  isProcessing?: boolean;
  /** Current submission state */
  submissionState?: SubmissionState;
  /** Context window usage percentage (0-100) */
  contextUsagePercent?: number;
  /** Whether in fork mode (positioned at a fork point) */
  isForkMode?: boolean;
  /**
   * Cancels the pending fork (TDP-AREQ7): the "Fork Instructions" label's ×
   * and Esc in the field while in fork mode. The card returns to normal.
   */
  onCancelFork?: () => void;
  /**
   * Where the fork-mode card stands (CARD-36): `inline` at its fork point in
   * the feed (no label: the place says it), stuck to the feed's `top` or
   * `bottom` edge (the label, with the direction of the fork point), or
   * undefined, docked at the page's bottom (a fork point with no feed row:
   * the label, without a direction).
   */
  forkEdge?: 'inline' | 'top' | 'bottom' | undefined;
  /** The fork point's time (`HH:MM`), in the label: "from 10:42". */
  forkFrom?: string | undefined;
  /** The stuck label's click: scroll back to the fork point. */
  onRevealFork?: (() => void) | undefined;
  /** Placeholder text for the input */
  placeholder?: string;
  /** Initial text value */
  initialText?: string;
  /** Whether the input is disabled */
  disabled?: boolean;
  /** Why it is disabled, shown under the field with a lock (CARD-34). */
  disabledReason?: string;

  // -- Model selection --
  /** Whether to show the model selector (default: true) */
  showModelSelector?: boolean;
  /** Available models (from API — arena options prefixed with ⚔) */
  availableModels?: string[];
  /** Selected models with instance counts */
  selectedModels?: ModelEntry[];
  /** Callback when model selection changes */
  onModelsChange?: (models: ModelEntry[]) => void;

  // -- Auto-save --
  /** Save status for auto-save indicator */
  saveStatus?: SaveStatusType;
  /** Retry a failed save (offered by the save status). */
  onSaveRetry?: () => void;

  // -- Validation --
  /** Validation error messages */
  validationErrors?: string[];

  // -- Spec suggestions --
  /** Spec suggestions panel props */
  specSuggestions?: SpecSuggestionsPanelProps;

  // -- Options --
  /** Callback when options button is clicked (if not provided, uses built-in LaunchOptionsModal) */
  onOptionsClick?: () => void;

  // -- Draft management --
  /** Callback to remove this draft (shows remove button) */
  onRemove?: () => void;

  // -- Text input callbacks --
  /** Callback on text input */
  onPromptInput?: (text: string) => void;
  /** Callback on keydown in textarea */
  onPromptKeyDown?: (e: KeyboardEvent) => void;
  /** Callback when textarea is focused */
  onPromptFocus?: () => void;
  /** Ref registration for textarea */
  registerPromptTextarea?: (el: HTMLTextAreaElement) => void;

  // -- The bottom row (the task page, the operator 2026-11-19) --
  /**
   * The bottom row's left end: the task page's view switch (Rich Text |
   * Terminal | LLM Traffic) and its spend indicator, whose popup holds the
   * choice of agents.
   */
  leading?: JSX.Element;
  /** Right-aligned just before the composer's buttons: the context indicator. */
  trailing?: JSX.Element;
  /**
   * The bottom row's centre: the task page's usage group (model, spend,
   * context, halts; the operator 2026-11-19). It is dropped (a container
   * query on the card) when the card is too narrow for it, so the row's other
   * items keep their room and the row never wraps.
   */
  center?: JSX.Element;
  /** The composer's buttons before the options and Go: attach files, record a voice message. */
  composerControls?: JSX.Element;
  /**
   * While `collapsed`: what takes the composer's buttons' place, right aligned
   * in their box (the Terminal view's Watch only, the operator 2026-11-19).
   */
  collapsedControls?: JSX.Element;
  /** What is attached to the next message (chips), above the bottom row. */
  attachments?: JSX.Element;
  /**
   * Only the bottom row: the text area, the composer's buttons and Go are
   * gone (the Terminal view, whose own input box takes the operator's typing).
   */
  collapsed?: boolean;
  /**
   * Flush with the column it sits in: no border or rounding of its own, the
   * column's background (the task page's centre, the operator 2026-11-19:
   * one background with subtle borders between sections).
   */
  flush?: boolean;
}

// =============================================================================
// Helper Components
// =============================================================================

/** A composer's send in progress (the Go button's tooltip, the suggest composer's button). */
export const sendingLabel = () => format(t`Sending…`);

/** The fork label's time: `· from 10:42`. */
function forkFromLabel(time: string): string {
  return format(t({ comment: 'time: the time of the fork point, such as 10:42' })`· from ${time}`);
}

/**
 * The stuck fork label's accessible name: where the fork point is (its time,
 * when known) and which way the click scrolls.
 */
function forkRevealLabel(time: string | undefined, up: boolean): string {
  if (time === undefined) {
    return up
      ? format(t`Fork Instructions, from the fork point: scroll up to the fork point`)
      : format(t`Fork Instructions, from the fork point: scroll down to the fork point`);
  }
  return up
    ? format(
        t({
          comment: 'time: the time of the fork point, such as 10:42',
        })`Fork Instructions, from ${time}: scroll up to the fork point`,
      )
    : format(
        t({
          comment: 'time: the time of the fork point, such as 10:42',
        })`Fork Instructions, from ${time}: scroll down to the fork point`,
      );
}

function ContextIndicator(props: { percent: number }): JSX.Element {
  const title = () => {
    const percent = props.percent;
    return format(
      t({
        comment: 'percent: the part of the context window used, a number',
      })`Context: ${percent}% used`,
    );
  };
  const ariaLabel = () => {
    const percent = props.percent;
    return format(
      t({
        comment: 'percent: the part of the context window used, a number',
      })`Context window ${percent}% used`,
    );
  };
  const radius = 8;
  const circumference = 2 * Math.PI * radius;
  const strokeDashoffset = () => circumference - (props.percent / 100) * circumference;

  const getColor = () => {
    if (props.percent >= 90) return 'text-status-error';
    if (props.percent >= 70) return 'text-status-warning';
    return 'text-brand';
  };

  return (
    <div
      class="flex items-center gap-1"
      title={title()}
      aria-label={ariaLabel()}
      data-testid="context-indicator"
    >
      <svg class="w-4 h-4 -rotate-90" viewBox="0 0 24 24">
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2.5"
          class="text-bdr-interactive"
        />
        <circle
          cx="12"
          cy="12"
          r={radius}
          fill="none"
          stroke="currentColor"
          stroke-width="2.5"
          stroke-linecap="round"
          stroke-dasharray={String(circumference)}
          stroke-dashoffset={strokeDashoffset()}
          class={`${getColor()} transition-all duration-slow`}
        />
      </svg>
      <span class="font-mono text-[11px] tabular-nums text-secondary">{props.percent}%</span>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

export function InstructionsCard(props: InstructionsCardProps): JSX.Element {
  // Each slot's content is built once (a slot read twice, by its `Show` and
  // its body, would build its JSX twice).
  const attachments = children(() => props.attachments);
  const leading = children(() => props.leading);
  const center = children(() => props.center);
  const trailing = children(() => props.trailing);
  const composerControls = children(() => props.composerControls);
  const collapsedControls = children(() => props.collapsedControls);
  const [text, setText] = createSignal(props.initialText ?? '');
  const [showOptions, setShowOptions] = createSignal(false);
  const isDisabled = () =>
    props.disabled ||
    props.submissionState === 'submitting' ||
    props.submissionState === 'unconfirmed';

  const canSubmit = () => text().trim().length > 0 && !isDisabled();

  const handleSubmit = (stay = false) => {
    if (!canSubmit()) return;
    const value = text().trim();
    if (stay && props.onSubmitAndStay) props.onSubmitAndStay(value);
    else props.onSubmit(value);
    // Sending and staying clears at once, for the next one (WHOME-AREQ10).
    if (props.submissionState !== 'submitting' || stay) setText('');
  };

  const isSending = () =>
    props.submissionState === 'submitting' || props.submissionState === 'unconfirmed';

  /**
   * Go is the shared primary button (CARD-23); empty, it is the one disabled
   * primary (CARD-24: a neutral fill with the muted label, the look of every
   * disabled dialog primary); sending, the brand fill faded with a spinner;
   * while the agent works it is Stop in the danger style. One fixed width,
   * so the swap and the sending spinner never move the row.
   */
  const submitButtonClass = () => (props.isProcessing ? 'btn-danger' : 'btn-primary');

  const hasValidationErrors = () => (props.validationErrors?.length ?? 0) > 0;
  const validationId = `instructions-validation-${createUniqueId()}`;
  const disabledId = `instructions-disabled-${createUniqueId()}`;

  // Esc in fork mode cancels the fork (TDP-AREQ7). A completion popup takes
  // Esc first (ComposerField); a handled Esc is marked so the page does not
  // also treat it as "leave the page".
  const handlePromptKeyDown = (event: KeyboardEvent) => {
    if (
      event.key === 'Escape' &&
      !event.defaultPrevented &&
      props.isForkMode &&
      props.onCancelFork
    ) {
      event.preventDefault();
      props.onCancelFork();
      return;
    }
    props.onPromptKeyDown?.(event);
  };

  /**
   * The fork's dismiss (CARD-36): one 24 px × named "Cancel the fork", in the
   * stuck or docked label's strip and alone at the inline card's top right.
   */
  const cancelForkButton = (testId: string) => (
    <Show when={props.onCancelFork}>
      <button
        type="button"
        class="inline-flex h-6 w-6 flex-none items-center justify-center rounded-md text-secondary hover:bg-surface-hover hover:text-primary focus-ring"
        aria-label={format(t`Cancel the fork`)}
        title={format(t`Cancel the fork (Esc)`)}
        data-testid={testId}
        onClick={() => props.onCancelFork?.()}
      >
        <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
          <path
            d="M3 3l6 6M9 3l-6 6"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
          />
        </svg>
      </button>
    </Show>
  );

  const submitButtonTitle = () => {
    if (props.isProcessing) return format(t`Stop the agent`);
    if (isSending()) return sendingLabel();
    if (!canSubmit()) {
      return props.disabled
        ? format(t`The input is disabled`)
        : format(t`Type an instruction first`);
    }
    return props.onSubmitAndStay
      ? format(t`Send and open (Enter) · Send and stay here (Ctrl+Enter / ⌘+Enter)`)
      : format(t`Send (Enter)`);
  };

  return (
    <div
      class={`
        @container relative
        ${props.flush ? 'bg-transparent' : 'bg-surface-input border rounded-lg'}
        text-xs leading-relaxed
        transition-all duration-base
        ${
          // Fork mode keeps the normal edge (the operator, 2026-11-25: no
          // yellow borders): the "Fork Instructions" chip says it.
          props.flush
            ? ''
            : // The card is the input (one frame, Design-System.md "Borders"):
              // the >= 3:1 control edge, brand while typing, the error edge
              // with a validation error; the field and the picker inside it
              // draw no edge of their own.
              hasValidationErrors()
              ? 'border-status-error'
              : 'border-bdr-interactive focus-within:border-brand focus-ring-within'
        }
      `}
      data-testid="instructions-card"
      data-popup-boundary
      data-submission-state={props.submissionState ?? 'idle'}
      data-fork-mode={props.isForkMode ?? false}
    >
      {/* The fork label (TDP-AREQ7, CARD-36): the card's header strip while
          it is stuck to an edge of the feed (or docked at the bottom with no
          feed place). Inline at the fork point the place says it, so no
          label, only the ×. The strip: an elevated fill across the card's top (no
          coloured edge or bar), "Fork Instructions · from 10:42" with the
          fork icon and, stuck, the arrow towards the fork point; clicking
          it scrolls back there. Its × cancels the fork. In flow, so it never
          covers the row above. */}
      {/* Inline, no label: only the same ×, at the card's top right, in a
          row of its own (so it never covers the field). */}
      <Show when={props.isForkMode && props.forkEdge === 'inline' && props.onCancelFork}>
        <div class="flex justify-end px-1 pt-1" data-testid="fork-inline-header">
          {cancelForkButton('fork-inline-dismiss')}
        </div>
      </Show>
      <Show when={props.isForkMode && props.forkEdge !== 'inline'}>
        <div
          class="flex min-h-8 items-center gap-1 rounded-t-[inherit] bg-surface-elevated ps-1.5 pe-1 text-xs"
          data-testid="fork-indicator"
          data-edge={props.forkEdge ?? 'docked'}
        >
          {(() => {
            const arrow = () =>
              props.forkEdge === 'top' ? '↑' : props.forkEdge === 'bottom' ? '↓' : '';
            const label = () => (
              <>
                <svg
                  class="h-3 w-3 flex-none text-status-waiting-text"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M8 7h12m0 0l-4-4m4 4l-4 4m0 6H4m0 0l4 4m-4-4l4-4"
                  />
                </svg>
                <span class="font-medium text-primary">{format(t`Fork Instructions`)}</span>
                <Show when={props.forkFrom}>
                  {time => <span class="truncate text-secondary">{forkFromLabel(time())}</span>}
                </Show>
                <Show when={arrow()}>
                  <span class="text-secondary" aria-hidden="true" data-testid="fork-direction">
                    {arrow()}
                  </span>
                </Show>
              </>
            );
            return (
              <Show
                when={arrow() && props.onRevealFork}
                fallback={
                  <span class="inline-flex min-h-6 min-w-0 items-center gap-1.5 px-1.5">
                    {label()}
                  </span>
                }
              >
                <button
                  type="button"
                  class="inline-flex min-h-6 min-w-0 items-center gap-1.5 rounded-md px-1.5 hover:bg-surface-hover focus-ring"
                  aria-label={forkRevealLabel(props.forkFrom, props.forkEdge === 'top')}
                  title={format(t`Scroll to the fork point`)}
                  data-testid="fork-reveal"
                  onClick={() => props.onRevealFork?.()}
                >
                  {label()}
                </button>
              </Show>
            );
          })()}
          <span class="flex-1" />
          {cancelForkButton('fork-indicator-dismiss')}
        </div>
      </Show>

      <Show when={!props.collapsed}>
        {/* The text area is visibly an input in both themes (CARD-2, HOME-37):
            the input fill, a >= 3:1 boundary and a focus ring. One line when
            empty, it wraps and grows upwards up to 40 % of the viewport, then
            scrolls (CARD-3, ds-composer-grow): the feed above gives way. */}
        <div class="relative px-3 pt-2 pb-2">
          <div
            class={`rounded-md px-2.5 py-1.5 transition-colors ${
              props.flush
                ? `border bg-surface-input focus-within:border-brand focus-ring-within ${
                    hasValidationErrors() ? 'border-status-error' : 'border-bdr-interactive'
                  }`
                : ''
            } ${isDisabled() ? 'cursor-not-allowed opacity-60' : ''}`}
            data-testid="instructions-field"
          >
            <ComposerField
              ref={props.registerPromptTextarea}
              value={text()}
              onValue={value => {
                setText(value);
                props.onPromptInput?.(value);
              }}
              onSend={stay => handleSubmit(stay)}
              autocomplete={props.autocomplete}
              onKeyDown={handlePromptKeyDown}
              onFocus={props.onPromptFocus}
              placeholder={props.placeholder ?? format(t`Enter your instructions...`)}
              disabled={isDisabled()}
              class={`
            block w-full bg-transparent text-primary ${COMPOSER_PROSE}
            placeholder:text-muted outline-none
            ${isDisabled() ? 'cursor-not-allowed' : ''}
          `}
              ghostClass={COMPOSER_PROSE}
              testId="instructions-input"
              sendAndStay={Boolean(props.onSubmitAndStay)}
              ariaLabel={format(t`Instructions input`)}
              ariaInvalid={hasValidationErrors()}
              ariaDescribedBy={
                [
                  hasValidationErrors() ? validationId : '',
                  props.disabled && props.disabledReason ? disabledId : '',
                ]
                  .filter(Boolean)
                  .join(' ') || undefined
              }
            />
          </div>
          {/* Validation errors, attached to the field (CARD-37): 12 px
              error text with an alert icon, the field's edge in the error
              colour; no chip boxes. */}
          <Show when={hasValidationErrors()}>
            <ul
              id={validationId}
              class="mt-1 space-y-0.5 text-xs text-status-error-text"
              data-testid="validation-errors"
            >
              <For each={props.validationErrors}>
                {error => (
                  <li class="flex items-center gap-1.5">
                    <svg
                      class="h-3.5 w-3.5 flex-none"
                      fill="none"
                      stroke="currentColor"
                      stroke-width="2"
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      viewBox="0 0 24 24"
                      aria-hidden="true"
                    >
                      <circle cx="12" cy="12" r="9" />
                      <path d="M12 8v4m0 4h.01" />
                    </svg>
                    <span>{error}</span>
                  </li>
                )}
              </For>
            </ul>
          </Show>
          {/* Why the card is disabled (CARD-34): a lock and the reason. */}
          <Show when={props.disabled && props.disabledReason}>
            <p
              id={disabledId}
              class="mt-1 flex items-center gap-1.5 text-xs text-secondary"
              data-testid="instructions-disabled-reason"
            >
              <svg
                class="h-3.5 w-3.5 flex-none"
                fill="none"
                stroke="currentColor"
                stroke-width="2"
                stroke-linecap="round"
                stroke-linejoin="round"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <rect x="5" y="11" width="14" height="9" rx="2" />
                <path d="M8 11V8a4 4 0 0 1 8 0v3" />
              </svg>
              <span>{props.disabledReason}</span>
            </p>
          </Show>
        </div>

        {/* Spec suggestions panel */}
        <Show when={props.specSuggestions?.isPanelVisible}>
          <SpecSuggestionsPanel {...props.specSuggestions!} />
        </Show>

        <Show when={attachments()}>
          <div class="flex flex-wrap gap-1 px-3 pb-1.5" data-testid="instructions-attachments">
            {attachments()}
          </div>
        </Show>
      </Show>

      {/* The submission's state, inline above the bottom row (CARD-32): never
          floating over the feed; the glyph carries the hue, the words stay
          the secondary text (AA in both themes). */}
      <Show when={props.submissionState === 'unconfirmed' || props.submissionState === 'confirmed'}>
        <div
          class="flex items-center gap-1.5 px-3 pb-1.5 text-xs text-secondary"
          role="status"
          data-testid={
            props.submissionState === 'unconfirmed'
              ? 'unconfirmed-indicator'
              : 'confirmed-indicator'
          }
        >
          <Show
            when={props.submissionState === 'unconfirmed'}
            fallback={
              <span class="text-status-success" aria-hidden="true">
                ✓
              </span>
            }
          >
            <span
              class="h-3 w-3 flex-none animate-spin rounded-full border-2 border-status-warning border-t-transparent motion-reduce:animate-none"
              aria-hidden="true"
            />
          </Show>
          <span>
            {props.submissionState === 'unconfirmed'
              ? format(t`Waiting for server confirmation…`)
              : format(t`Submitted successfully`)}
          </span>
        </div>
      </Show>

      {/* Action bar — one row that never wraps: [leading] [centre] [right controls]. The
          centre (the usage group) gives up, as the card narrows, its changes chip
          below 960 px, its halts chip below 740 px, its spending rate below
          600 px and itself below 440 px (container queries; CARD-10: shown at 1280
          with both sidebars open), so the view
          switch, the composer's buttons and Go keep their room at every width
          and the group is never clipped (the operator, 2026-11-19). */}
      <div
        class={`flex flex-nowrap items-center gap-1.5 px-3 overflow-visible ${props.collapsed ? 'py-1.5' : 'pb-1.5'}`}
        data-testid="instructions-bottom-row"
      >
        <Show when={leading()}>
          <div
            class="flex min-w-0 flex-none flex-nowrap items-center gap-1.5"
            data-testid="instructions-leading"
          >
            {leading()}
          </div>
        </Show>
        <Show when={center()}>
          <div
            class="hidden min-w-0 flex-1 items-center justify-center @min-[440px]:flex"
            data-testid="instructions-center"
          >
            {center()}
          </div>
        </Show>
        {/* Model selector (ModelsDropdown with arena modes) */}
        <Show when={props.showModelSelector !== false}>
          <div
            class={`flex-1 min-w-0 ${props.disabled ? 'pointer-events-none opacity-50' : ''}`}
            aria-disabled={props.disabled ? 'true' : undefined}
          >
            <ModelsDropdown
              compact
              {...(props.availableModels ? { availableModels: props.availableModels } : {})}
              {...(props.selectedModels ? { selectedModels: props.selectedModels } : {})}
              {...(props.onModelsChange ? { onSelectionChange: props.onModelsChange } : {})}
              placeholder={format(t({ ctx: 'agent picker placeholder' })`Agents`)}
            />
          </div>
        </Show>

        {/* Right controls: save + context + options + GO/STOP */}
        <div
          class={`flex items-center gap-1.5 flex-shrink-0 ${center() ? 'ms-auto @min-[440px]:ms-0' : 'ms-auto'}`}
        >
          <Show when={props.saveStatus}>
            {status => (
              <SaveStatus
                status={status()}
                {...(props.onSaveRetry ? { onRetry: props.onSaveRetry } : {})}
              />
            )}
          </Show>
          <Show when={props.contextUsagePercent !== undefined}>
            <ContextIndicator percent={props.contextUsagePercent!} />
          </Show>
          <Show when={trailing()}>
            <div class="flex flex-none items-center gap-1" data-testid="instructions-trailing">
              {trailing()}
            </div>
          </Show>
          {/* The composer's buttons keep their box in every view (the
              operator, 2026-11-19: "the cost indicators move around"): in the
              Terminal and LLM Traffic views they are hidden, not removed, so
              the centred usage group keeps its x. The Terminal view's own
              control (Watch only) takes their place. */}
          <div
            class="relative flex flex-none items-center"
            data-testid="instructions-composer-slot"
          >
            <div
              class={`flex flex-none items-center gap-1.5 ${props.collapsed ? 'invisible' : ''}`}
              aria-hidden={props.collapsed ? 'true' : undefined}
              data-testid="instructions-composer-buttons"
            >
              <Show when={composerControls()}>
                <div
                  class="flex flex-none items-center gap-1"
                  data-testid="instructions-composer-controls"
                >
                  {composerControls()}
                </div>
              </Show>
              <button
                onClick={e => {
                  e.stopPropagation();
                  if (props.onOptionsClick) {
                    props.onOptionsClick();
                  } else {
                    setShowOptions(true);
                  }
                }}
                class={barIconButtonClass({ on: showOptions() })}
                disabled={props.disabled}
                title={format(t`Advanced launch options`)}
                aria-label={format(t`Launch options`)}
                data-testid="options-button"
              >
                {/* Sliders: the launch options (CARD-22), the stroke icons of Attach and Record. */}
                <svg
                  class="h-4 w-4"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M4 7h9m4 0h3M4 17h3m4 0h9M15 5v4M9 15v4"
                  />
                </svg>
              </button>
              <button
                type="button"
                onClick={e => {
                  e.stopPropagation();
                  if (props.isProcessing) {
                    props.onStop?.();
                  } else {
                    handleSubmit(false);
                  }
                }}
                disabled={!props.isProcessing && !canSubmit()}
                class={`btn btn-sm h-7 w-16 px-2 ${submitButtonClass()}`}
                title={submitButtonTitle()}
                aria-label={
                  props.isProcessing ? format(t`Stop agent`) : format(t`Submit instructions`)
                }
                aria-busy={isSending() ? 'true' : undefined}
                data-testid="submit-button"
              >
                <Show when={props.isProcessing}>
                  <svg
                    class="h-3 w-3 flex-none"
                    fill="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <rect x="6" y="6" width="12" height="12" rx="1" />
                  </svg>
                </Show>
                {/* While sending, the shared busy primary (.btn-primary[aria-busy])
                    draws its spinner before the label. */}
                <span>
                  {props.isProcessing
                    ? format(t({ ctx: 'stop the agent' })`Stop`)
                    : format(t({ ctx: 'send the instructions' })`Go`)}
                </span>
              </button>
              {/* Remove this draft (draft cards): a 28 px icon button at the
                  row's end, visible at rest (CARD-39). */}
              <Show when={props.onRemove}>
                <button
                  type="button"
                  onClick={e => {
                    e.stopPropagation();
                    props.onRemove?.();
                  }}
                  class={barIconButtonClass()}
                  aria-label={format(t`Remove draft`)}
                  title={format(t`Remove draft task`)}
                  data-testid="remove-draft-button"
                >
                  <svg
                    class="h-4 w-4"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="2"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path d="M4 7h16M10 11v6M14 11v6M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12M9 7V4h6v3" />
                  </svg>
                </button>
              </Show>
            </div>
            <Show when={props.collapsed && collapsedControls()}>
              <div
                class="absolute inset-y-0 end-0 flex items-center justify-end gap-1.5"
                data-testid="instructions-collapsed-controls"
              >
                {collapsedControls()}
              </div>
            </Show>
          </div>
        </div>
      </div>

      {/* Built-in LaunchOptionsModal */}
      <Show when={!props.onOptionsClick}>
        <LaunchOptionsModal
          isOpen={showOptions()}
          onClose={() => setShowOptions(false)}
          onApply={options => console.log('Launch options:', options)}
        />
      </Show>
    </div>
  );
}

export default InstructionsCard;

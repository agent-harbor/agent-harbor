/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftTaskCardView — Pure presentational component for a draft task card.
 *
 * Design matches the NewTaskForm demo from agent-harbor.com:
 * - Floating label title (positioned on border like a fieldset legend)
 * - Cyan/brand colored border
 * - The composer's prose face (the instructions card's prompt), not mono
 * - Badge-style selectors with icons
 * - Styled "Go" button
 */

import { Show, For, createSignal } from 'solid-js';

import { format, t } from '../../../l10n';
import type { DraftCardViewProps } from '../../../viewmodel/draft-card-vm.js';
import type { AutocompleteVM } from '../../../viewmodel/autocomplete-vm.js';
import { COMPOSER_PROSE, ComposerField } from '../../task-details/ComposerField.js';
import { SaveStatus } from './SaveStatus.js';
import { ModelsDropdown } from '../../common/ModelsDropdown.js';
import { TomSelectComponent } from '../../common/TomSelect.js';
import { Icon } from '../../common/Icon/index.js';
import { branchLabel, repositoryLabel, type DraftRepository } from './draftCardUtils.js';
import { sessionCardSurface } from '../session/SessionCardView.js';
import { LaunchOptionsModal } from './LaunchOptionsModal.js';
import { SpecSuggestionsPanel } from './SpecSuggestionsPanel.js';

/**
 * A toolbar selector (repository, branch) inside the launcher: a 28 px ghost
 * select — no edge of its own (the launcher is the input and carries the one
 * control edge), the shared chevron in --text-secondary (app.css), the hover
 * fill on hover and focus, and a focus ring — an icon segment, then the
 * control (Design-System.md "Borders": no strong frame inside a strong frame).
 */
const DRAFT_SELECT =
  'flex h-7 items-center rounded-md hover:bg-surface-hover focus-within:bg-surface-hover focus-ring-within';
/** A toolbar button inside the launcher (Arena at rest, Options): a ghost button. */
const DRAFT_GHOST_BUTTON =
  'border-transparent text-secondary hover:text-primary hover:bg-surface-hover';

/**
 * Pure presentational view for a draft task card.
 * Matches the visual style of the NewTaskForm demo on agent-harbor.com.
 */
export const DraftTaskCardView = (
  props: DraftCardViewProps & {
    /** The prompt's autocomplete (WAC-AREQ1, a new task's); absent: none. */
    autocomplete?: AutocompleteVM;
  },
) => {
  const [arenaMode, setArenaMode] = createSignal(false);
  const [showOptions, setShowOptions] = createSignal(false);

  return (
    <article
      id={`draft-task-${props.draftId}`}
      data-testid="draft-task-card"
      aria-selected={props.isSelected}
      aria-label={format(t`New task`)}
      // The launcher is the page's main input, as the task composer: the input
      // fill and the >= 3:1 control edge, a brand edge when selected or being
      // typed in, no glow. The selects and buttons inside it are ghosts, so it
      // draws the one strong frame (DASH-81, Design-System.md "Borders").
      class={`
        group relative rounded-lg border text-xs leading-relaxed
        transition-colors duration-base
        ${
          props.isSelected
            ? sessionCardSurface({ selected: true })
            : 'border-bdr-interactive bg-surface-input focus-within:border-brand'
        }
      `}
    >
      {/* The reviewed design's compact box (the story's InstructionsCard): the
          prompt on top, a divided toolbar below. The "New Task" legend that sat on
          the border is gone with the old look; the card keeps its name as an
          aria-label. */}

      {/* Remove draft button */}
      <button
        onClick={() => {
          props.onRemove();
        }}
        class={`
          absolute top-1 end-1 flex h-7 w-7 cursor-pointer items-center
          justify-center rounded text-muted text-[11px] transition-colors
          hover:bg-status-error/15 hover:text-status-error-text
          focus-ring
        `}
        aria-label={format(t`Remove draft`)}
        title={format(t`Remove draft task`)}
      >
        <Icon variant="close" size="xs" />
      </button>

      {/* Prompt area - matches website's text input style */}
      <div class="relative px-3 pt-2 pb-3">
        {/* The composer's one field (ComposerField): the autocomplete of a
            new task and the send keys, Enter launching (PRD "Task Launch
            Keyboard Shortcuts"). It wraps and grows by whole lines
            (ds-composer-grow); inline in the list, the card grows downwards
            and its controls stay right under the text. */}
        <ComposerField
          ref={props.registerPromptTextarea}
          testId="draft-task-textarea"
          value={props.prompt}
          onValue={value => props.onPromptInput(value)}
          onSend={() => props.onSubmit()}
          autocomplete={props.autocomplete}
          onKeyDown={props.onPromptKeyDown}
          onFocus={props.onPromptFocus}
          placeholder={props.promptPlaceholder}
          class={`
            w-full rounded-md border-0 bg-transparent p-0 pe-16
            ${COMPOSER_PROSE} text-primary
            placeholder:text-muted
            focus:ring-0 focus:outline-none
          `}
          ghostClass={`${COMPOSER_PROSE} pe-16`}
          keepBottom={false}
          ariaLabel={format(t`Task description`)}
        />

        <div class="absolute end-3 bottom-2">
          <SaveStatus status={props.saveStatus} />
        </div>
      </div>

      {/* Spec suggestions panel */}
      <Show when={props.specSuggestions.isPanelVisible}>
        <SpecSuggestionsPanel {...props.specSuggestions} />
      </Show>

      {/* Validation errors */}
      <Show when={props.validationErrors && props.validationErrors.length > 0}>
        <div class="mx-3 mb-2 flex flex-wrap gap-1.5 text-[11px]" data-testid="validation-errors">
          <For each={props.validationErrors}>
            {error => (
              <span class="rounded border border-status-error/50 bg-status-error/10 px-1.5 py-0.5 text-status-error-text">
                {error}
              </span>
            )}
          </For>
        </div>
      </Show>

      {/* Execution controls - badge-style layout */}
      {/* The controls are UI, not code: the UI face at 12 px, the filter row's
          select size. */}
      <div class="flex flex-wrap items-center gap-1.5 overflow-visible border-t border-bdr-subtle px-3 py-1.5 font-[family-name:var(--font-manrope)] text-xs">
        {/* Arena mode toggle */}
        <button
          class={`
            self-center flex items-center gap-1
            rounded-md border px-1.5 py-1 h-7
            text-xs font-bold
            transition-colors duration-fast cursor-pointer
            focus-ring
          `}
          classList={{
            'text-brand border-brand bg-brand/10': arenaMode(),
            [DRAFT_GHOST_BUTTON]: !arenaMode(),
          }}
          aria-label={format(t`Toggle arena mode`)}
          title={format(t`Arena mode: run two agents side-by-side`)}
          onClick={() => setArenaMode(!arenaMode())}
        >
          ⚔ {format(t`ARENA`)}
        </button>

        {/* Repository badge-style selector */}
        <div class="flex items-center">
          <div class={DRAFT_SELECT}>
            <span class="flex items-center gap-1 py-1 pe-0.5 ps-1.5 text-secondary">
              <Icon variant="folder" size="xs" />
            </span>
            <TomSelectComponent<DraftRepository>
              id="repo-select"
              items={props.availableRepositories}
              selectedItem={props.selectedRepository}
              onSelect={props.onRepositoryChange}
              getDisplayText={(repository: DraftRepository) => repository.name}
              getKey={(repository: DraftRepository) => repository.id}
              getSearchTokens={(repository: DraftRepository) => {
                const base = repository.name.replace(/[^a-z0-9]/gi, '');
                return [base, ...(repository.keywords ?? [])];
              }}
              placeholder={repositoryLabel()}
              class="draft-compact-select max-w-36 border-0 bg-transparent text-xs truncate"
              testId="repo-selector"
            />
          </div>
        </div>

        {/* Repository-free tasks have no branch to select. */}
        <Show when={props.selectedRepository?.mode !== 'none'}>
          <div class="flex items-center">
            <div class={DRAFT_SELECT}>
              <span class="flex items-center gap-1 py-1 pe-0.5 ps-1.5 text-brand">
                <Icon variant="book" size="xs" />
              </span>
              <TomSelectComponent
                id="branch-select"
                items={props.availableBranches}
                selectedItem={props.selectedBranch}
                onSelect={props.onBranchChange}
                getDisplayText={(branch: string) => branch}
                getKey={(branch: string) => branch}
                getSearchTokens={(branch: string) => [branch.replace(/[^a-z0-9]/gi, '')]}
                placeholder={branchLabel()}
                class="draft-compact-select max-w-36 border-0 bg-transparent text-xs"
                testId="branch-selector"
              />
            </div>
          </div>
        </Show>

        {/* The agents: the instructions card's picker (one component, its
            28 px toolbar size), the chips by display name with 24 px −, +, ×. */}
        <ModelsDropdown
          compact
          testId="model-selector"
          availableModels={props.availableModels}
          selectedModels={props.agentSelections.map(selection => ({
            model: selection.model,
            count: selection.instances,
          }))}
          onSelectionChange={entries =>
            props.onAgentSelectionsChange(
              entries.map(entry => ({ model: entry.model, instances: entry.count })),
            )
          }
          placeholder={format(t`Models`)}
        />

        {/* Arena mode: VS separator and opponent placeholder */}
        <Show when={arenaMode()}>
          <span class="self-center text-xs font-bold text-secondary">
            {format(t({ comment: 'versus, between the two agents of an arena run' })`VS`)}
          </span>
          <div class="flex items-center">
            <div class="flex h-7 items-center rounded-md border border-status-error/50 bg-surface-input">
              <span class="flex items-center gap-1 py-1 pe-0.5 ps-1.5 text-xs font-bold text-status-error-text">
                🆚
              </span>
              <span class="px-2 py-1 text-xs text-secondary">{format(t`Select opponent...`)}</span>
            </div>
          </div>
        </Show>

        {/* Right side: Options + Go */}
        <div class="ms-auto flex items-center gap-1.5 self-center">
          {/* Options button */}
          <button
            class={`
              text-xs flex items-center justify-center
              h-7 w-7
              border rounded-md ${DRAFT_GHOST_BUTTON}
              transition-colors duration-fast cursor-pointer
              focus-ring
            `}
            aria-label={format(t`Launch options`)}
            title={format(t`Advanced launch options`)}
            onClick={() => setShowOptions(true)}
          >
            ≡
          </button>

          {/* Go: the one primary (the shared .btn-primary, 28 px), as on the
              task page and in the instructions card; disabled, the neutral
              disabled primary; while submitting, the brand fill faded. */}
          <button
            type="button"
            onClick={() => {
              props.onSubmit();
            }}
            disabled={Boolean(!props.canSubmit || props.isSubmitting)}
            aria-busy={props.isSubmitting ? 'true' : undefined}
            class="btn btn-primary btn-sm h-7 px-3"
            aria-label={format(t`Create task`)}
          >
            <Show when={props.isSubmitting} fallback={format(t({ ctx: 'launch a task' })`Go`)}>
              <span class="animate-pulse motion-reduce:animate-none">...</span>
            </Show>
          </button>
        </div>
      </div>
      <LaunchOptionsModal
        isOpen={showOptions()}
        onClose={() => setShowOptions(false)}
        extensions={props.launchExtensions}
        {...(props.launchFleet !== undefined ? { fleet: props.launchFleet } : {})}
        {...(props.launchAccounts !== undefined ? { accounts: props.launchAccounts } : {})}
        {...(props.launchScheduling !== undefined
          ? {
              schedulingVM: props.launchScheduling.vm,
              onSchedule: props.launchScheduling.onSchedule,
            }
          : {})}
        onApply={options => props.onApplyLaunchOptions(options)}
      />
    </article>
  );
};

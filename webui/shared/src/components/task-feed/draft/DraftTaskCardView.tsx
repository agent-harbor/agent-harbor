/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftTaskCardView — Pure presentational component for a draft task card.
 *
 * Design matches the NewTaskForm demo from agent-harbor.com:
 * - Floating label title (positioned on border like a fieldset legend)
 * - Cyan/brand colored border
 * - Monospace font with small text
 * - Badge-style selectors with icons
 * - Styled "Go" button
 */

import { Show, For, createSignal } from 'solid-js';

import type { DraftCardViewProps } from '../../../viewmodel/draft-card-vm.js';
import { SaveStatus } from './SaveStatus.js';
import { ModelMultiSelect } from './ModelMultiSelect.js';
import { TomSelectComponent } from '../../common/TomSelect.js';
import { Icon } from '../../common/Icon/index.js';
import type { DraftRepository } from './draftCardUtils.js';
import { LaunchOptionsModal } from './LaunchOptionsModal.js';
import { SpecSuggestionsPanel } from './SpecSuggestionsPanel.js';

/**
 * Pure presentational view for a draft task card.
 * Matches the visual style of the NewTaskForm demo on agent-harbor.com.
 */
export const DraftTaskCardView = (props: DraftCardViewProps) => {
  const [arenaMode, setArenaMode] = createSignal(false);
  const [showOptions, setShowOptions] = createSignal(false);

  return (
    <article
      id={`draft-task-${props.draftId}`}
      data-testid="draft-task-card"
      aria-selected={props.isSelected}
      aria-label="New task"
      class={`
        relative rounded-lg border
        bg-surface-overlay font-mono text-[10px] leading-relaxed
        transition-all duration-200
        group
      `}
      classList={{
        'border-brand/50 ring-1 ring-cyan-400/30 shadow-[0_0_20px_rgba(0,255,247,0.12)]':
          props.isSelected,
        'border-white/[0.08] hover:border-white/[0.12] focus-within:border-cyan-500/30':
          !props.isSelected,
      }}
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
          absolute top-1 right-1 flex h-7 w-7 cursor-pointer items-center
          justify-center rounded text-muted text-[11px] transition-colors
          hover:bg-red-900/50 hover:text-red-400
          focus-visible:ring-2 focus-visible:ring-cyan-400
          focus-visible:ring-offset-1 focus-visible:ring-offset-surface-card
        `}
        aria-label="Remove draft"
        title="Remove draft task"
      >
        <Icon variant="close" size="xs" />
      </button>

      {/* Prompt area - matches website's text input style */}
      <div class="relative px-3 pt-2 pb-3">
        <textarea
          ref={props.registerPromptTextarea}
          data-testid="draft-task-textarea"
          value={props.prompt}
          onInput={event => {
            props.onPromptInput(event.currentTarget.value);
          }}
          onKeyDown={props.onPromptKeyDown}
          onFocus={props.onPromptFocus}
          placeholder={props.promptPlaceholder}
          class={`
            w-full resize-none rounded-md border-0 bg-transparent p-0 pr-16
            text-[11px] text-primary font-mono
            placeholder:text-muted
            focus:ring-0 focus:outline-none
          `}
          rows="3"
          aria-label="Task description"
        />

        <div class="absolute right-3 bottom-2">
          <SaveStatus status={props.saveStatus} />
        </div>
      </div>

      {/* Spec suggestions panel */}
      <Show when={props.specSuggestions.isPanelVisible}>
        <SpecSuggestionsPanel {...props.specSuggestions} />
      </Show>

      {/* Validation errors */}
      <Show when={props.validationErrors && props.validationErrors.length > 0}>
        <div class="mx-3 mb-2 flex flex-wrap gap-1.5 text-[10px]" data-testid="validation-errors">
          <For each={props.validationErrors}>
            {error => (
              <span class="rounded border border-red-900/50 bg-red-900/10 px-1.5 py-0.5 text-red-400">
                {error}
              </span>
            )}
          </For>
        </div>
      </Show>

      {/* Execution controls - badge-style layout */}
      <div class="flex flex-wrap items-center gap-1.5 border-t border-white/[0.04] px-3 py-1.5 text-[10px] overflow-visible">
        {/* Arena mode toggle */}
        <button
          class={`
            self-center flex items-center gap-1
            rounded-md border px-1.5 py-1 h-7
            text-[9px] font-bold
            transition-colors duration-150 cursor-pointer
            focus-visible:ring-2 focus-visible:ring-cyan-400
            focus-visible:ring-offset-1 focus-visible:ring-offset-surface-card
          `}
          classList={{
            'text-brand border-brand/50 bg-brand/10': arenaMode(),
            'text-muted border-bdr hover:text-secondary hover:border-bdr': !arenaMode(),
          }}
          aria-label="Toggle arena mode"
          title="Arena mode: run two agents side-by-side"
          onClick={() => setArenaMode(!arenaMode())}
        >
          ⚔ ARENA
        </button>

        {/* Repository badge-style selector */}
        <div class="flex items-center">
          <div class="bg-surface-hover/80 rounded-md border border-bdr flex items-center h-7">
            <span class="px-1.5 py-1 flex items-center gap-1 text-muted border-r border-bdr">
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
              placeholder="Repository"
              class="w-36 border-0 bg-transparent text-[10px] truncate"
              testId="repo-selector"
            />
          </div>
        </div>

        {/* Repository-free tasks have no branch to select. */}
        <Show when={props.selectedRepository?.mode !== 'none'}>
          <div class="flex items-center">
            <div class="bg-surface-hover/80 rounded-md border border-bdr flex items-center h-7">
              <span class="px-1.5 py-1 flex items-center gap-1 text-brand border-r border-bdr">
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
                placeholder="Branch"
                class="w-24 border-0 bg-transparent text-[10px]"
                testId="branch-selector"
              />
            </div>
          </div>
        </Show>

        {/* Model badge-style selector */}
        <div class="flex items-center">
          <div class="bg-surface-hover/80 rounded-md border border-bdr flex items-center h-7">
            <span
              class="px-1.5 py-1 flex items-center gap-1 border-r border-bdr"
              classList={{
                'text-brand': arenaMode(),
                'text-purple-400': !arenaMode(),
              }}
            >
              <Show when={arenaMode()} fallback={<Icon variant="cpu" size="xs" />}>
                <span class="text-[9px] font-bold">1ST</span>
              </Show>
            </span>
            <ModelMultiSelect
              availableModels={props.availableModels}
              selectedModels={props.agentSelections}
              onSelectionChange={props.onAgentSelectionsChange}
              placeholder="Models"
              testId="model-selector"
              class="min-w-[200px] border-0 bg-transparent text-[10px]"
            />
          </div>
        </div>

        {/* Arena mode: VS separator and opponent placeholder */}
        <Show when={arenaMode()}>
          <span class="text-muted text-[9px] font-bold self-center">VS</span>
          <div class="flex items-center">
            <div class="bg-surface-hover/80 rounded-md border border-red-900/30 flex items-center h-7">
              <span class="px-1.5 py-1 flex items-center gap-1 text-red-400 border-r border-red-900/30 text-[9px] font-bold">
                🆚
              </span>
              <span class="px-2 py-1 text-[10px] text-secondary">Select opponent...</span>
            </div>
          </div>
        </Show>

        {/* Right side: Options + Go */}
        <div class="ml-auto flex items-center gap-1.5 self-center">
          {/* Options button */}
          <button
            class={`
              text-[11px] flex items-center justify-center
              h-7 w-7
              border rounded-md
              text-muted border-bdr
              hover:text-primary hover:border-bdr
              transition-colors duration-150 cursor-pointer
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-1 focus-visible:ring-offset-surface-card
            `}
            aria-label="Launch options"
            title="Advanced launch options"
            onClick={() => setShowOptions(true)}
          >
            ≡
          </button>

          {/* Go button - styled like website */}
          <button
            onClick={() => {
              props.onSubmit();
            }}
            disabled={Boolean(!props.canSubmit || props.isSubmitting)}
            class={`
              text-[10px] flex items-center gap-1
              border rounded px-2.5 h-7
              transition-colors duration-150 cursor-pointer
              focus-visible:ring-2 focus-visible:ring-cyan-400
              focus-visible:ring-offset-1 focus-visible:ring-offset-surface-card
            `}
            classList={{
              'text-green-400 border-green-900/50 bg-green-900/10 hover:bg-green-900/20': Boolean(
                props.canSubmit && !props.isSubmitting,
              ),
              'text-muted border-bdr bg-transparent cursor-not-allowed': Boolean(
                !props.canSubmit || props.isSubmitting,
              ),
            }}
            aria-label="Create task"
          >
            <Show when={props.isSubmitting} fallback={<>⏎ Go</>}>
              <span class="animate-pulse">...</span>
            </Show>
          </button>
        </div>
      </div>
      <LaunchOptionsModal
        isOpen={showOptions()}
        onClose={() => setShowOptions(false)}
        extras={props.launchExtras}
        {...(props.launchFleet !== undefined ? { fleet: props.launchFleet } : {})}
        {...(props.launchAccounts !== undefined ? { accounts: props.launchAccounts } : {})}
        onApply={options => props.onApplyLaunchOptions(options)}
      />
    </article>
  );
};

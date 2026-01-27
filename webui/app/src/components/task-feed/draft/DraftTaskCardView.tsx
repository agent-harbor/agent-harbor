/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftTaskCardView -- Pure presentational component for a draft task card.
 *
 * This component accepts pre-computed props (from DraftCardVM) and renders
 * the card UI without any context reads, SSE subscriptions, or side effects.
 * It is fully testable via Storybook with hardcoded props.
 *
 * The rendered structure matches the original DraftTaskCard + DraftPromptEditor
 * + DraftExecutionControls components exactly, preserving all data-testid
 * attributes, CSS classes, and ARIA attributes.
 */

import type { DraftCardViewProps } from '../../../viewmodel/draft-card-vm';
import { SaveStatus } from './SaveStatus';
import { ModelMultiSelect } from './ModelMultiSelect';
import { TomSelectComponent } from '../../common/TomSelect';
import type { DraftRepository } from './draftCardUtils';
import {
  DEFAULT_DRAFT_REPOSITORIES,
  DEFAULT_BRANCH_OPTIONS,
  DEFAULT_MODEL_OPTIONS,
} from './DraftExecutionControls';

/**
 * Pure presentational view for a draft task card.
 *
 * Renders the exact same HTML structure, CSS classes, and data-testid
 * attributes as the original DraftTaskCard component tree, but derives all
 * display values from the provided props rather than from contexts or hooks.
 */
export const DraftTaskCardView = (props: DraftCardViewProps) => {
  return (
    <article
      id={`draft-task-${props.draftId}`}
      data-testid="draft-task-card"
      aria-selected={props.isSelected}
      class="relative rounded-lg p-4"
      classList={{
        'bg-blue-50 border-2 border-blue-500': props.isSelected,
        'bg-white border border-slate-200': !props.isSelected,
      }}
    >
      {/* Remove draft button */}
      <button
        onClick={() => {
          props.onRemove();
        }}
        class={`
          absolute top-2 right-2 flex h-6 w-6 cursor-pointer items-center
          justify-center rounded text-slate-400 transition-colors
          hover:bg-red-50 hover:text-red-600
          focus-visible:ring-2 focus-visible:ring-blue-500
          focus-visible:ring-offset-2
        `}
        aria-label="Remove draft"
        title="Remove draft task"
      >
        ✕
      </button>

      {/* Prompt editor section (inline, replaces DraftPromptEditor) */}
      <div class="relative mb-3">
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
            w-full resize-none rounded-md border border-slate-200 p-3 pr-20
            text-sm
            focus:border-transparent focus:ring-2 focus:ring-blue-500
            focus:outline-none
          `}
          rows="2"
          aria-label="Task description"
        />

        <div class="absolute right-2 bottom-2">
          <SaveStatus status={props.saveStatus} />
        </div>
      </div>

      {/* Execution controls section (inline, replaces DraftExecutionControls) */}
      <div class="flex flex-wrap items-center gap-3">
        <div class="flex flex-col">
          <label for="repo-select" class="sr-only">
            Repository
          </label>
          <TomSelectComponent<DraftRepository>
            id="repo-select"
            items={DEFAULT_DRAFT_REPOSITORIES}
            selectedItem={props.selectedRepository}
            onSelect={props.onRepositoryChange}
            getDisplayText={(repository: DraftRepository) => repository.name}
            getKey={(repository: DraftRepository) => repository.id}
            getSearchTokens={(repository: DraftRepository) => {
              const base = repository.name.replace(/[^a-z0-9]/gi, '');
              return [base, ...(repository.keywords ?? [])];
            }}
            placeholder="Repository"
            class="w-48"
            testId="repo-selector"
          />
        </div>

        <div class="flex flex-col">
          <label for="branch-select" class="sr-only">
            Branch
          </label>
          <TomSelectComponent
            id="branch-select"
            items={DEFAULT_BRANCH_OPTIONS}
            selectedItem={props.selectedBranch}
            onSelect={props.onBranchChange}
            getDisplayText={(branch: string) => branch}
            getKey={(branch: string) => branch}
            getSearchTokens={(branch: string) => [branch.replace(/[^a-z0-9]/gi, '')]}
            placeholder="Branch"
            class="w-32"
            testId="branch-selector"
          />
        </div>

        <div class="flex min-w-48 flex-col">
          <label for="model-select" class="sr-only">
            Models
          </label>
          <ModelMultiSelect
            availableModels={DEFAULT_MODEL_OPTIONS}
            selectedModels={props.agentSelections}
            onSelectionChange={props.onAgentSelectionsChange}
            placeholder="Models"
            testId="model-selector"
            class="flex-1"
          />
        </div>

        <div class="flex items-center gap-2">
          <button
            onClick={() => {
              props.onSubmit();
            }}
            disabled={Boolean(!props.canSubmit || props.isSubmitting)}
            class={`
              rounded-md px-5 py-1.5 text-sm font-medium whitespace-nowrap
              transition-colors
            `}
            classList={{
              'bg-blue-600 text-white hover:bg-blue-700 focus-visible:ring-2 focus-visible:ring-offset-2 focus-visible:ring-blue-500 cursor-pointer':
                Boolean(props.canSubmit && !props.isSubmitting),
              'bg-slate-300 text-slate-500 cursor-not-allowed': Boolean(
                !props.canSubmit || props.isSubmitting,
              ),
            }}
            aria-label="Create task"
          >
            {props.submitButtonText}
          </button>
        </div>
      </div>
    </article>
  );
};

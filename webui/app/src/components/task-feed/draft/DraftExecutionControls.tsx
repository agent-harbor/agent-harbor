/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { ModelMultiSelect } from './ModelMultiSelect';
import { TomSelectComponent } from '../../common/TomSelect';
import type { DraftRepository } from './draftCardUtils';
import { useDraftCardState } from '../../../contexts/DraftContext';

/**
 * Arena modes appear at the top of the model picker, separated by a divider.
 * When selected, the server pairs two models of comparable ELO for blind comparison.
 * See specs/Public/ArenaMode.md for the full specification.
 */
export const ARENA_MODEL_OPTIONS = [
  '⚔ Arena: High Effort',
  '⚔ Arena: Balanced',
  '⚔ Arena: Low Cost',
  '⚔ Arena: Random',
];

export interface DraftExecutionControlsProps {
  /** Available repositories to choose from */
  availableRepositories?: DraftRepository[];
  /** Available branch names to choose from */
  availableBranches?: string[];
  /** Available model names to choose from */
  availableModels?: string[];
}

export const DraftExecutionControls = (props: DraftExecutionControlsProps) => {
  const state = useDraftCardState();

  const repositories = () => props.availableRepositories ?? [];
  const branches = () => props.availableBranches ?? [];
  const models = () => props.availableModels ?? [];

  return (
    <div class="flex flex-wrap items-center gap-3">
      <div class="flex flex-col">
        <label for="repo-select" class="sr-only">
          Repository
        </label>
        <TomSelectComponent<DraftRepository>
          id="repo-select"
          items={repositories()}
          selectedItem={state.selectedRepository()}
          onSelect={state.changeRepository}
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
          items={branches()}
          selectedItem={state.selectedBranch()}
          onSelect={state.changeBranch}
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
          availableModels={models()}
          selectedModels={state.AgentSelections()}
          onSelectionChange={state.changeAgentSelections}
          placeholder="Models"
          testId="model-selector"
          class="flex-1"
        />
      </div>

      <div class="flex items-center gap-2">
        <button
          onClick={() => {
            void state.submit();
          }}
          disabled={Boolean(!state.canSubmit() || state.isSubmitting())}
          class={`
            rounded-md px-5 py-1.5 text-sm font-medium whitespace-nowrap
            transition-colors
          `}
          classList={{
            'bg-blue-600 text-heading hover:bg-blue-700 focus-visible:ring-2 focus-visible:ring-offset-2 focus-visible:ring-blue-500 cursor-pointer':
              Boolean(state.canSubmit() && !state.isSubmitting()),
            'bg-slate-300 text-slate-500 cursor-not-allowed': Boolean(
              !state.canSubmit() || state.isSubmitting(),
            ),
          }}
          aria-label="Create task"
        >
          {state.isSubmitting() ? '...' : 'Go'}
        </button>
      </div>
    </div>
  );
};

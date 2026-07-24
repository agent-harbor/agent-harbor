/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftTaskCard -- Connected wrapper component.
 *
 * This component reads from the DraftCardStateProvider context, constructs
 * a DraftCardVM, and delegates all rendering to the pure DraftTaskCardView.
 *
 * Consumers import `DraftTaskCard` with the same props interface as before:
 * `{ draft: DraftTask }`. This is a drop-in replacement for the original
 * monolithic component.
 */

import { createMemo } from 'solid-js';

import { type DraftTask } from '../../../lib/api.js';
import { DraftCardStateProvider, useDraftCardState } from '../../../contexts/DraftContext';
import { DraftTaskCardView } from './DraftTaskCardView';
import { DraftCardVM } from '../../../viewmodel/draft-card-vm';
import type { DraftRepository } from './draftCardUtils';

export type DraftTaskCardProps = {
  draft: DraftTask;
  /** Available repositories to choose from (from API) */
  availableRepositories?: DraftRepository[];
  /** Available branch names to choose from (from API) */
  availableBranches?: string[];
  /** Available model names to choose from (from API) */
  availableModels?: string[];
};

/**
 * Connected DraftTaskCard wrapper.
 *
 * Wraps the card in a DraftCardStateProvider (which sets up auto-save,
 * agent selection, and other stateful logic), then delegates to
 * DraftTaskCardContent which reads context and produces view props.
 */
export const DraftTaskCard = (props: DraftTaskCardProps) => (
  <DraftCardStateProvider draft={props.draft}>
    <DraftTaskCardContent
      availableRepositories={props.availableRepositories ?? []}
      availableBranches={props.availableBranches ?? []}
      availableModels={props.availableModels ?? []}
    />
  </DraftCardStateProvider>
);

/**
 * Inner connected component that reads DraftCardState context, builds
 * a DraftCardVM, and passes the resulting view props to DraftTaskCardView.
 */
const DraftTaskCardContent = (props: {
  availableRepositories: DraftRepository[];
  availableBranches: string[];
  availableModels: string[];
}) => {
  const state = useDraftCardState();

  // Build the VM reactively -- SolidJS will re-run this memo when any
  // upstream signal changes, producing fresh view props.
  const viewProps = createMemo(() => {
    const vm = new DraftCardVM({
      draft: state.draft(),
      isSelected: state.isSelected(),
      prompt: state.prompt(),
      saveStatus: state.saveStatus(),
      availableRepositories: props.availableRepositories,
      availableBranches: props.availableBranches,
      availableModels: props.availableModels,
      selectedRepository: state.selectedRepository(),
      selectedBranch: state.selectedBranch(),
      agentSelections: state.AgentSelections(),
      canSubmit: state.canSubmit(),
      isSubmitting: state.isSubmitting(),
      onPromptInput: state.schedulePromptSave,
      onPromptKeyDown: state.onPromptKeyDown,
      onPromptFocus: state.onPromptFocus,
      registerPromptTextarea: state.registerPromptTextarea,
      onRepositoryChange: state.changeRepository,
      onBranchChange: state.changeBranch,
      onAgentSelectionsChange: state.changeAgentSelections,
      onSubmit: () => {
        void state.submit();
      },
      onRemove: () => {
        void state.removeDraft();
      },
      launchExtras: state.launchExtras(),
      onApplyLaunchOptions: state.applyLaunchOptions,
      specSuggestions: state.specSuggestionsProps(),
    });
    return vm.viewProps;
  });

  // Keep the stateful suggestions object explicit instead of relying solely on
  // a reactive object spread. Solid's optimized CSR build can briefly expose
  // the newly recomputed spread without this nested property, which crashes
  // the dashboard before first paint when DraftTaskCardView reads it.
  return <DraftTaskCardView {...viewProps()} specSuggestions={state.specSuggestionsProps()} />;
};

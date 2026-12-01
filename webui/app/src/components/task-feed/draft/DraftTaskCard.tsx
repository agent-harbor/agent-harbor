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

import { createEffect, createMemo } from 'solid-js';

import { type DraftTask } from '../../../lib/api.js';
import { DraftCardStateProvider, useDraftCardState } from '../../../contexts/DraftContext';
import { DraftTaskCardView } from '@agent-harbor/webui-shared/components/task-feed/draft/DraftTaskCardView';
import { DraftCardVM } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import type { DraftRepository } from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';

export type DraftTaskCardProps = {
  draft: DraftTask;
  /** Available repositories to choose from (from API) */
  availableRepositories?: DraftRepository[];
  /** Available branch names to choose from (from API) */
  availableBranches?: string[];
  /**
   * The selected repository's default branch, once known.
   *
   * `specs/WebUI-PRD.md` §"Branch Selector Details" specifies
   * "**Default**: Current branch or main/master — applies once a repository is
   * selected, not to the repository-free default." A draft that already carries
   * a branch keeps it (that IS its current branch); this value only fills the
   * gap for a repo-backed draft whose branch is still unset.
   */
  defaultBranch?: string | null;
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
      defaultBranch={props.defaultBranch ?? null}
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
  defaultBranch: string | null;
  availableModels: string[];
}) => {
  const state = useDraftCardState();

  // PRD §"Branch Selector Details" — "**Default**: Current branch or
  // main/master — applies once a repository is selected, not to the
  // repository-free default."
  //
  // A repository selection carries its default branch through
  // `buildRepositoryUpdate`, so this effect only covers the remaining case: a
  // repo-backed draft that reaches us with no branch (e.g. persisted before its
  // repository was indexed, or from a server that reports no `defaultBranch`).
  // Once the live branch list resolves, adopt the detected default so the draft
  // becomes launchable instead of sitting on an unsatisfiable `canSubmit`.
  createEffect(() => {
    const repository = state.selectedRepository();
    if (!repository || repository.mode === 'none') return;
    // Never override the draft's own current branch.
    if (state.selectedBranch()) return;
    const fallback = props.defaultBranch;
    // Only adopt a branch the live list actually contains, so a stale default
    // can never write a non-existent branch onto the draft.
    if (!fallback || !props.availableBranches.includes(fallback)) return;
    state.changeBranch(fallback);
  });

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
      interaction: state.interaction(),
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
      launchExtensions: state.launchExtensions(),
      ...(state.launchFleet() !== undefined ? { launchFleet: state.launchFleet()! } : {}),
      ...(state.launchAccounts() !== undefined ? { launchAccounts: state.launchAccounts()! } : {}),
      ...(state.launchScheduling !== undefined ? { launchScheduling: state.launchScheduling } : {}),
      onApplyLaunchOptions: state.applyLaunchOptions,
      specSuggestions: state.specSuggestionsProps(),
    });
    return vm.viewProps;
  });

  // Keep the stateful suggestions object explicit instead of relying solely on
  // a reactive object spread. Solid's optimized CSR build can briefly expose
  // the newly recomputed spread without this nested property, which crashes
  // the dashboard before first paint when DraftTaskCardView reads it.
  return (
    <DraftTaskCardView
      {...viewProps()}
      specSuggestions={state.specSuggestionsProps()}
      autocomplete={state.autocomplete}
    />
  );
};

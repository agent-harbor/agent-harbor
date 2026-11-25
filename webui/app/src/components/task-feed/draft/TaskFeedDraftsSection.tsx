/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show, createEffect, createMemo } from 'solid-js';
import type { RepositoryCatalog } from '@agent-harbor/webui-shared/state/repository-catalog';

import { DraftTaskCard } from './DraftTaskCard';
import {
  NO_REPOSITORY,
  type DraftRepository,
} from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';
import { useDrafts } from '../../../contexts/DraftContext';

type TaskFeedDraftsSectionProps = {
  availableModels: string[];
  /**
   * Repository / branch catalog supplied by the dashboard route (see
   * `routes/(app)/dashboard.tsx`), exactly as `availableModels` is.
   *
   * Optional so this section stays a pure list boundary: without a catalog the
   * repository selector offers only the repository-free entry and the branch
   * selector stays empty, which is the correct rendering for a deployment whose
   * server indexes no repositories.
   */
  repositoryCatalog?: RepositoryCatalog;
};

export const TaskFeedDraftsSection = (props: TaskFeedDraftsSectionProps) => {
  const { drafts } = useDrafts();
  // Solid's <For> keys its children by item identity. LiveStore deliberately
  // publishes fresh DraftTask objects after a refresh or server save, so
  // iterating those objects directly would remount the entire card (including
  // transient editor and TomSelect state) even though the durable draft is the
  // same entity. Iterate stable IDs instead and resolve each card's current
  // value reactively. This also lets <For> move an existing card when ordering
  // changes and dispose it only when its ID is actually removed.
  const draftIds = createMemo(() => drafts().map(draft => draft.id));
  const draftsById = createMemo(() => new Map(drafts().map(draft => [draft.id, draft])));

  /**
   * The repository options every card offers.
   *
   * `specs/WebUI-PRD.md` §"Repository Selector Details" requires both
   * halves of this list: "Local mode: Auto-populated from previously used
   * repositories" (the catalog, ordered most-recently-used first) and
   * "Repository-free option: The selector always offers an explicit 'No
   * repository' entry". The repository-free entry stays FIRST so it remains the
   * discoverable default for the repository-free new-draft baseline.
   *
   * `id` is the repository URL rather than the server's opaque repository id
   * because that is the identity a draft persists — `toRepository` derives
   * `DraftRepository.id` from `draft.repo.url`, and TomSelect matches the
   * selected item to an option by that key.
   */
  const availableRepositories = createMemo<DraftRepository[]>(() => {
    const catalog = props.repositoryCatalog;
    if (!catalog) {
      return [NO_REPOSITORY];
    }
    return [
      NO_REPOSITORY,
      ...catalog.repositories().map(repository => ({
        id: repository.url,
        name: repository.name,
        mode: 'git' as const,
        url: repository.url,
        // Carrying the repository's default branch here is what implements the
        // PRD's "Default: Current branch or main/master — applies once a
        // repository is selected": `buildRepositoryUpdate` writes this branch
        // onto the draft as part of the repository change.
        ...(repository.defaultBranch ? { branch: repository.defaultBranch } : {}),
        ...(repository.keywords ? { keywords: repository.keywords } : {}),
      })),
    ];
  });

  return (
    <Show when={drafts().length > 0}>
      <div class="space-y-3">
        <For each={draftIds()}>
          {draftId => {
            const draft = createMemo(() => {
              const current = draftsById().get(draftId);
              if (!current) {
                throw new Error(`Draft ${draftId} disappeared without a collection update`);
              }
              return current;
            });

            /**
             * The repository URL this card's branch list is keyed by.
             *
             * Repository-free drafts have no checkout and therefore no branch
             * selector at all (`DraftTaskCardView` guards on
             * `selectedRepository?.mode !== 'none'`), so they never request
             * branches.
             */
            const repositoryUrl = createMemo(() => {
              const repo = draft().repo;
              if (!repo || repo.mode === 'none') {
                return null;
              }
              return repo.url ?? null;
            });

            // "Live autocomplete from git repository" (PRD §"Branch Selector
            // Details"): request this repository's branches as soon as the card
            // knows which repository it is on, and again whenever that changes.
            // `ensureBranches` is idempotent and debounced, so re-running this
            // effect cannot produce duplicate requests.
            createEffect(() => {
              props.repositoryCatalog?.ensureBranches(repositoryUrl());
            });

            const availableBranches = createMemo(
              () => props.repositoryCatalog?.branchesFor(repositoryUrl()) ?? [],
            );

            const defaultBranch = createMemo(
              () => props.repositoryCatalog?.defaultBranchFor(repositoryUrl()) ?? null,
            );

            return (
              <DraftTaskCard
                draft={draft()}
                availableRepositories={availableRepositories()}
                availableBranches={availableBranches()}
                defaultBranch={defaultBranch()}
                availableModels={props.availableModels}
              />
            );
          }}
        </For>
      </div>
    </Show>
  );
};

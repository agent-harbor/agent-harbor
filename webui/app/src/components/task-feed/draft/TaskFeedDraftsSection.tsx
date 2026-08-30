/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show, createMemo } from 'solid-js';

import { DraftTaskCard } from './DraftTaskCard';
import { NO_REPOSITORY } from './draftCardUtils';
import { useDrafts } from '../../../contexts/DraftContext';

type TaskFeedDraftsSectionProps = {
  availableModels: string[];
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

            return (
              <DraftTaskCard
                draft={draft()}
                availableRepositories={[NO_REPOSITORY]}
                availableModels={props.availableModels}
              />
            );
          }}
        </For>
      </div>
    </Show>
  );
};

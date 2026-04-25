/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DashboardContent — Main dashboard page content with InstructionsCard,
 * filter bar, and session card grid.
 *
 * Production-ready component — no Storybook-specific code or mock data.
 * All data comes via props.
 *
 * Keyboard shortcuts:
 * - Ctrl+N / Cmd+N: Create new draft task
 * - ↑↓: Navigate through cards
 * - Escape: Close any open filter dropdowns
 */

import { For, Show, type JSX } from 'solid-js';

import { InstructionsCard, type InstructionsCardProps } from '../task-details/InstructionsCard';
import { FilterBar, type FilterBarProps } from './FilterBar';
import {
  InputRequiredIndicator,
  type InputRequiredIndicatorProps,
} from '../common/InputRequiredIndicator';

// =============================================================================
// Types
// =============================================================================

export interface DashboardContentProps {
  /** Draft InstructionsCard configurations */
  drafts: InstructionsCardProps[];
  /** Session cards (rendered via a slot/render prop) */
  renderSessions: () => JSX.Element;
  /** Whether there are any sessions to show */
  hasSession: boolean;
  /** Filter bar configuration */
  filters: FilterBarProps;
  /** Called when Ctrl+N is pressed (create new draft) */
  onNewDraft?: () => void;
  /** Watch/inbox indicator props — shown on the filter bar line */
  watchIndicator?: InputRequiredIndicatorProps;
}

// =============================================================================
// Component
// =============================================================================

export function DashboardContent(props: DashboardContentProps) {
  // Keyboard navigation
  const handleKeyDown = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'n') {
      e.preventDefault();
      props.onNewDraft?.();
      return;
    }
  };

  return (
    <section
      data-testid="dashboard"
      class="flex h-full flex-col"
      role="region"
      aria-label="Dashboard"
      tabindex="0"
      onKeyDown={handleKeyDown}
    >
      <section class="flex-1 overflow-y-auto" role="region" tabindex="0" aria-label="Dashboard">
        <div class="p-4">
          {/* Draft InstructionsCards */}
          <Show when={props.drafts.length > 0}>
            <div class="mb-2">
              <div class="space-y-3">
                <For each={props.drafts}>
                  {draft => (
                    <InstructionsCard
                      {...draft}
                      {...(props.drafts.length > 1 && draft.onRemove
                        ? { onRemove: draft.onRemove }
                        : {})}
                    />
                  )}
                </For>
              </div>
            </div>
          </Show>

          {/* Filters + Watch + Sessions */}
          <Show when={props.hasSession}>
            <div class="flex items-center mb-2 mt-1">
              <FilterBar {...props.filters} />
              <Show when={props.watchIndicator}>
                <div class="ml-auto">
                  <InputRequiredIndicator {...props.watchIndicator!} />
                </div>
              </Show>
            </div>
            {props.renderSessions()}
          </Show>

          {/* Empty state */}
          <Show when={props.drafts.length === 0 && !props.hasSession}>
            <div class="flex flex-col items-center justify-center py-24 text-center">
              <div class="mb-6 h-16 w-16 rounded-2xl bg-brand/10 border border-brand/20 flex items-center justify-center">
                <svg
                  class="h-8 w-8 text-brand"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="1.5"
                    d="M12 4v16m8-8H4"
                  />
                </svg>
              </div>
              <h3 class="mb-2 text-xl font-bold text-heading">No tasks yet</h3>
              <p class="text-sm text-secondary max-w-md">
                Press{' '}
                <span class="font-mono text-primary bg-gray-800 px-1.5 py-0.5 rounded text-xs">
                  Ctrl+N
                </span>{' '}
                to create your first draft task and start an agent session.
              </p>
            </div>
          </Show>
        </div>
      </section>
    </section>
  );
}

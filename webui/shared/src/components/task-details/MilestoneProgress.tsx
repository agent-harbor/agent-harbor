// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, For, Show, createEffect, createSignal } from 'solid-js';

import type { MilestoneProgressResponse } from '../../api.js';
import { MilestoneProgressVM } from '../../viewmodel/milestone-progress-vm.js';

// =============================================================================
// Props Interfaces
// =============================================================================

/** Props for the compact progress bar (used in session cards). */
export interface MilestoneProgressBarProps {
  /** Task ID to fetch milestone progress for. When provided, fetches from API. */
  taskId?: string;
  /** Pre-loaded milestone data (skips API fetch when provided). */
  data?: MilestoneProgressResponse | null;
  /** Host-provided milestone fetcher. */
  fetchMilestones?: (taskId: string) => Promise<MilestoneProgressResponse | null>;
}

/** Props for the expanded milestone detail view. */
export interface MilestoneDetailViewProps {
  /** Task ID to fetch milestone progress for. When provided, fetches from API. */
  taskId?: string;
  /** Pre-loaded milestone data (skips API fetch when provided). */
  data?: MilestoneProgressResponse | null;
  /** Host-provided milestone fetcher. */
  fetchMilestones?: (taskId: string) => Promise<MilestoneProgressResponse | null>;
}

// =============================================================================
// Components
// =============================================================================

const BAR_FILL = {
  active: 'bg-brand-primary',
  done: 'bg-status-success',
  blocked: 'bg-status-error',
} as const;

/** Compact progress bar for task cards */
export const MilestoneProgressBar: Component<MilestoneProgressBarProps> = props => {
  const [fetched, setFetched] = createSignal<MilestoneProgressResponse | null>(null);
  let fetchRequestSeq = 0;

  createEffect(() => {
    const requestSeq = ++fetchRequestSeq;
    setFetched(null);
    if (props.data !== undefined || !props.taskId || !props.fetchMilestones) return;

    void props
      .fetchMilestones(props.taskId)
      .then(data => {
        if (requestSeq === fetchRequestSeq) {
          setFetched(data);
        }
      })
      .catch(() => {
        if (requestSeq === fetchRequestSeq) {
          setFetched(null);
        }
      });
  });

  const resolvedData = () => (props.data !== undefined ? props.data : fetched());

  const vm = () => new MilestoneProgressVM(resolvedData());

  return (
    <Show
      when={vm().hasData}
      fallback={<div class="text-xs text-muted">No milestone data available.</div>}
    >
      <div class="milestone-progress-bar" data-state={vm().barState}>
        {/* The track and the part done, in the theme's tokens: brand while
            under way, success when done, error when a milestone is blocked. */}
        <div class="h-1 w-full overflow-hidden rounded-full bg-[var(--ring-track)]">
          <div
            class={`h-full rounded-full transition-all duration-300 ${BAR_FILL[vm().barState]}`}
            style={{ width: `${vm().progressPercent}%` }}
          />
        </div>
        <div class="mt-1 text-xs text-secondary">
          {vm().currentMilestoneLabel ?? vm().progressText}
        </div>
      </div>
    </Show>
  );
};

/** Expanded milestone detail view */
export const MilestoneDetailView: Component<MilestoneDetailViewProps> = props => {
  const [fetched, setFetched] = createSignal<MilestoneProgressResponse | null>(null);
  let fetchRequestSeq = 0;

  createEffect(() => {
    const requestSeq = ++fetchRequestSeq;
    setFetched(null);
    if (props.data !== undefined || !props.taskId || !props.fetchMilestones) return;

    void props
      .fetchMilestones(props.taskId)
      .then(data => {
        if (requestSeq === fetchRequestSeq) {
          setFetched(data);
        }
      })
      .catch(() => {
        if (requestSeq === fetchRequestSeq) {
          setFetched(null);
        }
      });
  });

  const resolvedData = () => (props.data !== undefined ? props.data : fetched());

  const vm = () => new MilestoneProgressVM(resolvedData());

  return (
    <Show
      when={vm().hasData}
      fallback={<div class="px-3 py-2 text-xs text-muted">No milestone data available.</div>}
    >
      <div class="milestone-detail-view space-y-3">
        <For each={vm().files}>
          {file => {
            const fileVM = () =>
              new MilestoneProgressVM({ taskId: '', files: [file], pendingFeedback: [] });
            return (
              <div class="space-y-2">
                <h4 class="text-sm font-semibold text-heading">{file.title}</h4>
                <div class="mb-2 text-xs text-secondary">
                  Progress: {file.summary.progressPercent}% ({file.summary.completedMilestones}/
                  {file.summary.totalMilestones} milestones)
                </div>
                <For each={fileVM().milestoneItems}>
                  {item => (
                    <div class={`rounded-r border-l-2 bg-surface-hover p-2 ${item.statusColor}`}>
                      <div class="text-sm text-primary">
                        <span class="mr-1.5">{item.statusIcon}</span>
                        <span class="font-semibold">{item.id}</span>: {item.title}
                      </div>
                      <div class="mt-0.5 pl-5 text-xs text-secondary">
                        {item.deliverableText} | Tests: {item.verificationText}
                      </div>
                    </div>
                  )}
                </For>
              </div>
            );
          }}
        </For>
      </div>
    </Show>
  );
};

export default MilestoneProgressBar;

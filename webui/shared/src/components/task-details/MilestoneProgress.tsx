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
    <Show when={vm().hasData}>
      <div class="milestone-progress-bar">
        {/* Progress bar track */}
        <div class="w-full h-1 bg-gray-800 rounded-sm overflow-hidden">
          {/* Progress bar fill */}
          <div
            class="h-full bg-cyan-400 transition-all duration-300"
            style={{ width: `${vm().progressPercent}%` }}
          />
        </div>
        {/* Label */}
        <div class="text-xs text-gray-400 mt-1">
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
      fallback={<div class="text-xs text-gray-500 px-3 py-2">No milestone data available.</div>}
    >
      <div class="milestone-detail-view space-y-3">
        <For each={vm().files}>
          {file => {
            const fileVM = () =>
              new MilestoneProgressVM({ taskId: '', files: [file], pendingFeedback: [] });
            return (
              <div class="space-y-2">
                <h4 class="text-sm font-semibold text-gray-200">{file.title}</h4>
                <div class="text-xs text-gray-400 mb-2">
                  Progress: {file.summary.progressPercent}% ({file.summary.completedMilestones}/
                  {file.summary.totalMilestones} milestones)
                </div>
                <For each={fileVM().milestoneItems}>
                  {item => (
                    <div class={`p-2 bg-gray-900 border-l-2 ${item.statusColor} rounded-r`}>
                      <div class="text-sm text-gray-200">
                        <span class="mr-1.5">{item.statusIcon}</span>
                        <span class="font-semibold">{item.id}</span>: {item.title}
                      </div>
                      <div class="text-xs text-gray-400 mt-0.5 pl-5">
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

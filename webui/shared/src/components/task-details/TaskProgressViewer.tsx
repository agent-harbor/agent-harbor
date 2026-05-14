/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskProgressViewer — Unified popup showing milestones and sessions.
 *
 * Milestones are the plan, sessions are the execution — two views of the
 * same thing. A toggle switch alternates between MilestoneTracker and
 * SessionGraph views.
 *
 * Triggered by clicking any progress bar (dashboard cards, sidebar, top bar).
 */

import { createSignal, Show, type JSX } from 'solid-js';
import { MilestoneTracker } from './MilestoneTracker.js';
import { SessionGraph } from './SessionGraph.js';
import type { Milestone } from '../../viewmodel/milestone-vm.js';
import type { SessionInfo } from '../../viewmodel/session-breadcrumbs-vm.js';

// =============================================================================
// Types
// =============================================================================

export type ViewMode = 'milestones' | 'sessions';

export interface TaskProgressViewerProps {
  isOpen: boolean;
  onClose: () => void;
  taskName?: string;
  /** Milestones data */
  milestones: Milestone[];
  currentMilestone?: string;
  /** Sessions data */
  sessions: SessionInfo[];
  currentSessionId: string;
  onNavigate: (sessionId: string) => void;
}

// =============================================================================
// Component
// =============================================================================

export function TaskProgressViewer(props: TaskProgressViewerProps): JSX.Element {
  const [viewMode, setViewMode] = createSignal<ViewMode>('milestones');

  return (
    <Show when={props.isOpen}>
      <div
        class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
        onClick={() => props.onClose()}
        data-testid="task-progress-viewer"
      >
        <div
          class="w-full max-w-lg max-h-[80vh] bg-surface-page border border-bdr rounded-xl shadow-2xl shadow-black/50 flex flex-col overflow-hidden"
          onClick={e => e.stopPropagation()}
        >
          {/* Header with toggle */}
          <div class="flex items-center justify-between px-4 py-2.5 border-b border-bdr flex-shrink-0">
            <div class="flex items-center gap-3">
              {/* View toggle */}
              <div class="flex rounded-md border border-white/[0.08] overflow-hidden">
                <button
                  onClick={() => setViewMode('milestones')}
                  class={`text-[10px] px-2.5 py-1 cursor-pointer transition-colors ${
                    viewMode() === 'milestones'
                      ? 'bg-cyan-500/15 text-cyan-400'
                      : 'text-muted hover:text-primary'
                  }`}
                >
                  Milestones
                </button>
                <button
                  onClick={() => setViewMode('sessions')}
                  class={`text-[10px] px-2.5 py-1 cursor-pointer transition-colors border-l border-white/[0.08] ${
                    viewMode() === 'sessions'
                      ? 'bg-cyan-500/15 text-cyan-400'
                      : 'text-muted hover:text-primary'
                  }`}
                >
                  Sessions
                </button>
              </div>
              <Show when={props.taskName}>
                <span class="text-xs text-secondary truncate">{props.taskName}</span>
              </Show>
            </div>
            <button
              onClick={() => props.onClose()}
              class="text-muted hover:text-primary cursor-pointer p-1"
            >
              ✕
            </button>
          </div>

          {/* Content */}
          <div class="flex-1 overflow-y-auto">
            <Show when={viewMode() === 'milestones'}>
              <div class="p-4">
                <MilestoneTracker
                  milestones={props.milestones}
                  {...(props.currentMilestone ? { currentMilestone: props.currentMilestone } : {})}
                />
              </div>
            </Show>
            <Show when={viewMode() === 'sessions'}>
              <SessionGraph
                sessions={props.sessions}
                currentSessionId={props.currentSessionId}
                onNavigate={props.onNavigate}
              />
            </Show>
          </div>
        </div>
      </div>
    </Show>
  );
}

export default TaskProgressViewer;

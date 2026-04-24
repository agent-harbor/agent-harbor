/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * MilestonesViewer — Popup modal showing milestone progress.
 *
 * Triggered by clicking any progress bar (dashboard cards, sidebar,
 * task details top bar). Shows the full MilestoneTracker inside a modal.
 */

import { Show, type JSX } from 'solid-js';
import { MilestoneTracker, type MilestoneTrackerProps } from './MilestoneTracker';

// =============================================================================
// Types
// =============================================================================

export interface MilestonesViewerProps extends MilestoneTrackerProps {
  isOpen: boolean;
  onClose: () => void;
  taskName?: string;
}

// =============================================================================
// Component
// =============================================================================

export function MilestonesViewer(props: MilestonesViewerProps): JSX.Element {
  return (
    <Show when={props.isOpen}>
      <div
        class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/60 backdrop-blur-sm"
        onClick={() => props.onClose()}
        data-testid="milestones-viewer"
      >
        <div
          class="w-full max-w-lg max-h-[80vh] bg-surface-page border border-default rounded-xl shadow-2xl shadow-black/50 flex flex-col overflow-hidden"
          onClick={e => e.stopPropagation()}
        >
          {/* Header */}
          <div class="flex items-center justify-between px-4 py-3 border-b border-default flex-shrink-0">
            <div>
              <span class="text-xs font-bold uppercase tracking-wider text-muted">Milestones</span>
              <Show when={props.taskName}>
                <span class="text-xs text-secondary ml-2">{props.taskName}</span>
              </Show>
            </div>
            <button
              onClick={() => props.onClose()}
              class="text-muted hover:text-primary cursor-pointer p-1"
            >
              ✕
            </button>
          </div>

          {/* Milestone tracker */}
          <div class="flex-1 overflow-y-auto p-4">
            <MilestoneTracker
              milestones={props.milestones}
              {...(props.currentMilestone ? { currentMilestone: props.currentMilestone } : {})}
            />
          </div>
        </div>
      </div>
    </Show>
  );
}

export default MilestonesViewer;

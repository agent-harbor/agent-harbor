/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskPhaseIndicator — Shows which phase a long-horizon task is in.
 *
 * Compact horizontal indicator showing: Research → Planning → Implementation → Review → Complete
 * Current phase is highlighted; completed phases show as filled dots.
 */

import { For, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export type TaskPhase = 'research' | 'planning' | 'implementation' | 'review' | 'complete';

export interface TaskPhaseIndicatorProps {
  /** Current phase of the task */
  currentPhase: TaskPhase;
  /** Whether this is a simple (one-off) task — hides the indicator */
  isSimple?: boolean;
}

// =============================================================================
// Constants
// =============================================================================

const PHASES: Array<{ phase: TaskPhase; label: string; icon: string }> = [
  { phase: 'research', label: 'Research', icon: '◎' },
  { phase: 'planning', label: 'Planning', icon: '▤' },
  { phase: 'implementation', label: 'Implement', icon: '⚙' },
  { phase: 'review', label: 'Review', icon: '⊘' },
  { phase: 'complete', label: 'Complete', icon: '✓' },
];

const PHASE_INDEX: Record<TaskPhase, number> = {
  research: 0,
  planning: 1,
  implementation: 2,
  review: 3,
  complete: 4,
};

// =============================================================================
// Component
// =============================================================================

export function TaskPhaseIndicator(props: TaskPhaseIndicatorProps): JSX.Element {
  if (props.isSimple) {
    return <></>;
  }

  const currentIdx = () => PHASE_INDEX[props.currentPhase];

  return (
    <div
      class="flex items-center gap-0.5"
      data-testid="task-phase-indicator"
      title={`Phase: ${props.currentPhase}`}
    >
      <For each={PHASES}>
        {(phaseInfo, idx) => {
          const isCompleted = () => idx() < currentIdx();
          const isCurrent = () => idx() === currentIdx();
          const isFuture = () => idx() > currentIdx();

          return (
            <>
              {/* Connector line (not before first) */}
              {idx() > 0 && (
                <div
                  class={`w-2 h-px ${isCompleted() || isCurrent() ? 'bg-cyan-500/50' : 'bg-gray-700'}`}
                />
              )}

              {/* Phase dot */}
              <div
                class={`
                  flex items-center justify-center rounded-full transition-colors
                  ${
                    isCurrent()
                      ? 'w-4 h-4 bg-cyan-500/20 border border-cyan-400 text-cyan-400'
                      : isCompleted()
                        ? 'w-3 h-3 bg-green-500/30 text-green-400'
                        : 'w-3 h-3 bg-gray-800 text-gray-600'
                  }
                `}
                title={`${phaseInfo.label}${isCurrent() ? ' (current)' : isCompleted() ? ' (done)' : ''}`}
              >
                <span class={`text-[7px] font-bold ${isFuture() ? 'opacity-40' : ''}`}>
                  {isCompleted() ? '✓' : phaseInfo.icon}
                </span>
              </div>
            </>
          );
        }}
      </For>
    </div>
  );
}

export default TaskPhaseIndicator;

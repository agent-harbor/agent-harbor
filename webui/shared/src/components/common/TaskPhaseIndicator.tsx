/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskPhaseIndicator — Shows which phase a long-horizon task is in.
 *
 * Compact horizontal indicator showing: Research → Planning → Implementation → Review → Complete
 * Done phases are filled success dots, the current one a brand ring with its
 * label, pending ones an outlined ring (DASH-41), all on theme tokens so the
 * order reads the same in both themes.
 */

import { For, Show, type JSX } from 'solid-js';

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
  // U+FE0E: the gear as a text glyph, as its peers, never the colour emoji.
  { phase: 'implementation', label: 'Implement', icon: '\u2699\uFE0E' },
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
  const currentIdx = () => PHASE_INDEX[props.currentPhase];

  return (
    <Show when={!props.isSimple}>
      <div
        class="flex items-center gap-1"
        data-testid="task-phase-indicator"
        title={`Phase: ${props.currentPhase}`}
      >
        <For each={PHASES}>
          {(phaseInfo, idx) => {
            const isCompleted = () => idx() < currentIdx();
            const isCurrent = () => idx() === currentIdx();

            return (
              <>
                {/* Connector line (not before first) */}
                {idx() > 0 && (
                  <div
                    class={`h-px w-2 ${isCompleted() || isCurrent() ? 'bg-status-success' : 'bg-bdr-interactive'}`}
                  />
                )}

                {/* Phase dot */}
                <div
                  class={`
                    flex flex-none items-center justify-center rounded-full transition-colors
                    ${
                      isCurrent()
                        ? 'h-4 w-4 border-[1.5px] border-brand bg-brand/15 text-brand'
                        : isCompleted()
                          ? 'h-3.5 w-3.5 bg-status-success text-text-inverse'
                          : 'h-3.5 w-3.5 border-[1.5px] border-bdr-interactive text-muted'
                    }
                  `}
                  title={`${phaseInfo.label}${isCurrent() ? ' (current)' : isCompleted() ? ' (done)' : ''}`}
                >
                  <span class="text-[9px] font-bold leading-none" aria-hidden="true">
                    {isCompleted() ? '✓' : phaseInfo.icon}
                  </span>
                </div>
                <Show when={isCurrent()}>
                  <span class="text-[11px] font-medium text-heading">{phaseInfo.label}</span>
                </Show>
              </>
            );
          }}
        </For>
      </div>
    </Show>
  );
}

export default TaskPhaseIndicator;

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HarnessActivityCards -- Specialized cards for harness event types.
 *
 * Three Solid.js components for the harness session event types:
 * - SubAgentActivityCard: Sub-agent lifecycle events (spawned, progress, completed, failed)
 * - DelegationActivityCard: Delegation phase events with sub-agent counts
 * - OrchestrationActivityCard: REST API orchestration actions with per-kind icons
 *
 * All cards wrap the shared ActivityCard component for consistent layout.
 *
 * **Design Guidelines**:
 * - SubAgent: indigo accent (text-indigo-400)
 * - Delegation: teal accent (text-teal-400)
 * - Orchestration: amber accent (text-amber-400)
 */

import { For, Show, type JSX } from 'solid-js';

import { ActivityCard } from './ActivityCard.js';

// =============================================================================
// SubAgentActivityCard
// =============================================================================

/**
 * Props for the SubAgentActivityCard component.
 */
export interface SubAgentActivityCardProps {
  /** Sub-agent session identifier */
  subAgentId: string;
  /** Parent session that spawned this sub-agent */
  parentSessionId: string;
  /** Latest activity summary (from VM) */
  latestActivity: string;
  /** Activity lines for display (like dashboard task cards) */
  activityLines?: string[];
  /** Sub-agent status */
  status?: 'spawned' | 'running' | 'completed' | 'failed';
  /** Number of events received */
  eventCount?: number;
  /** Whether sub-agent is still active */
  isActive?: boolean;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
  /** Callback when user wants to drill into sub-agent activity */
  onDrillDown?: (subAgentId: string) => void;
}

/**
 * Status dot color mapping for sub-agent status.
 */
const STATUS_DOT_COLORS: Record<string, string> = {
  spawned: 'bg-yellow-400',
  running: 'bg-green-400',
  completed: 'bg-gray-400',
  failed: 'bg-red-400',
};

/**
 * Activity card for sub-agent lifecycle events.
 *
 * Shows the sub-agent identity, current status badge, latest activity,
 * and event count. Accumulates state from the SubAgentCardVM.
 */
export function SubAgentActivityCard(props: SubAgentActivityCardProps): JSX.Element {
  const title = () => `Sub-Agent: ${props.latestActivity}`;
  const statusDotColor = () => STATUS_DOT_COLORS[props.status ?? 'spawned'] ?? 'bg-gray-400';

  return (
    <ActivityCard
      type="sub-agent"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div class="space-y-1.5" data-testid="sub-agent-card">
        <div class="flex items-center gap-2 text-xs">
          <span
            class={`inline-block w-1.5 h-1.5 rounded-full ${statusDotColor()}`}
            aria-label={`Status: ${props.status ?? 'spawned'}`}
          />
          <span class="font-mono text-indigo-400/80 text-[10px]">{props.subAgentId}</span>
          <Show when={props.eventCount && props.eventCount > 0}>
            <span class="text-text-ghost">{'\u00B7'}</span>
            <span class="text-text-ghost">{props.eventCount} events</span>
          </Show>
        </div>
        <p class="text-xs text-secondary">{props.latestActivity}</p>
        <Show when={props.activityLines?.length}>
          <ul class="space-y-0.5 text-[11px] text-muted">
            <For each={props.activityLines}>{line => <li class="truncate">{line}</li>}</For>
          </ul>
        </Show>
        <Show when={props.onDrillDown}>
          <button
            class="mt-2 flex items-center gap-1.5 text-xs font-medium text-indigo-400 hover:text-indigo-300 bg-indigo-400/10 hover:bg-indigo-400/20 px-2 py-1 rounded transition-colors"
            onClick={() => props.onDrillDown?.(props.subAgentId)}
            data-testid="sub-agent-drill-down"
          >
            <span>View activity</span>
            <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M9 5l7 7-7 7"
              />
            </svg>
          </button>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// DelegationActivityCard
// =============================================================================

/**
 * Props for the DelegationActivityCard component.
 */
export interface DelegationActivityCardProps {
  /** Delegation lifecycle kind (started, step, completed) */
  kind: string;
  /** Human-readable description of the delegation phase */
  description: string;
  /** Number of currently active sub-agents */
  activeSubAgents: number;
  /** Total sub-agents in the delegation */
  totalSubAgents: number;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

/**
 * Activity card for delegation lifecycle events.
 *
 * Shows the delegation phase, a description, and active/total sub-agent counts.
 */
export function DelegationActivityCard(props: DelegationActivityCardProps): JSX.Element {
  const title = () =>
    `Delegation ${props.kind}: ${props.description} (${props.activeSubAgents}/${props.totalSubAgents} agents)`;

  return (
    <ActivityCard
      type="delegation"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div class="space-y-2" data-testid="delegation-card">
        <div class="flex items-center gap-2">
          <span class="text-xs font-semibold uppercase tracking-wide text-teal-400">
            {props.kind}
          </span>
          <span class="text-xs text-gray-500">
            {props.activeSubAgents}/{props.totalSubAgents} agents
          </span>
        </div>
        <Show when={props.description}>
          <p class="text-sm text-gray-300">{props.description}</p>
        </Show>
        {/* Progress bar */}
        <div class="h-1 w-full rounded-full bg-gray-800 overflow-hidden">
          <div
            class="h-full rounded-full bg-teal-400 transition-all duration-300"
            style={{
              width:
                props.totalSubAgents > 0
                  ? `${(props.activeSubAgents / props.totalSubAgents) * 100}%`
                  : '0%',
            }}
          />
        </div>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// OrchestrationActivityCard
// =============================================================================

/**
 * Icon mapping for orchestration event kinds.
 */
const ORCHESTRATION_ICONS: Record<string, string> = {
  task_created: '\u2795', // +
  session_created: '\u25B6', // play
  snapshot_created: '\uD83D\uDCF8', // camera
  branch_created: '\uD83D\uDD00', // shuffle
  milestone_updated: '\uD83C\uDFC1', // flag
  review_requested: '\uD83D\uDC41', // eye
  memory_updated: '\uD83E\uDDE0', // brain
  specs_searched: '\uD83D\uDD0D', // magnifying glass
  prompt_sent: '\uD83D\uDCAC', // speech bubble
  session_cancelled: '\u23F9', // stop
};

/**
 * Props for the OrchestrationActivityCard component.
 */
export interface OrchestrationActivityCardProps {
  /** Orchestration event kind */
  kind: string;
  /** Target session ID if applicable */
  targetSessionId?: string;
  /** Human-readable description of the orchestration action */
  description: string;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

/**
 * Activity card for orchestration REST API actions.
 *
 * Renders a distinct icon per orchestration kind, with the kind label and
 * a description. Optionally shows the target session ID.
 */
export function OrchestrationActivityCard(props: OrchestrationActivityCardProps): JSX.Element {
  const icon = () => ORCHESTRATION_ICONS[props.kind] ?? '\uD83C\uDFAF'; // fallback: target
  const title = () => `${icon()} ${props.kind}: ${props.description}`;

  return (
    <ActivityCard
      type="orchestration"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div class="space-y-2" data-testid="orchestration-card">
        <div class="flex items-center gap-2">
          <span class="text-lg" aria-hidden="true">
            {icon()}
          </span>
          <span class="text-xs font-semibold uppercase tracking-wide text-amber-400">
            {props.kind}
          </span>
        </div>
        <p class="text-sm text-gray-300">{props.description}</p>
        <Show when={props.targetSessionId}>
          <div class="flex items-center gap-1.5 text-xs text-gray-500">
            <span>Target:</span>
            <span class="font-mono text-amber-300/80">{props.targetSessionId}</span>
          </div>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default {
  SubAgentActivityCard,
  DelegationActivityCard,
  OrchestrationActivityCard,
};

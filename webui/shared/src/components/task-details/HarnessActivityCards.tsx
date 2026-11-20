/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HarnessActivityCards -- Specialized cards for harness event types.
 *
 * Three Solid.js components for the harness session event types:
 * - SubAgentActivityCard: Sub-agent lifecycle events (spawned, progress, completed, failed)
 * - DelegationActivityCard: Delegation phase events with sub-agent counts
 * - OrchestrationActivityCard: REST API orchestration actions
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
import { modelDisplayName } from '../../lib/model-display-name.js';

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
      <div class="min-w-0 space-y-1.5" data-testid="sub-agent-card">
        <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
          <span
            class={`inline-block w-1.5 h-1.5 rounded-full ${statusDotColor()}`}
            aria-label={`Status: ${props.status ?? 'spawned'}`}
          />
          <span class="min-w-0 break-all font-mono text-indigo-400/80 text-[10px]">
            {props.subAgentId}
          </span>
          <Show when={props.eventCount && props.eventCount > 0}>
            <span class="text-text-ghost">{'\u00B7'}</span>
            <span class="text-text-ghost">{props.eventCount} events</span>
          </Show>
        </div>
        <p class="text-xs text-secondary break-words">{props.latestActivity}</p>
        <Show when={props.activityLines?.length}>
          <ul class="space-y-0.5 text-[11px] text-muted">
            <For each={props.activityLines}>{line => <li class="min-w-0 truncate">{line}</li>}</For>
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
      <div class="min-w-0 space-y-2" data-testid="delegation-card">
        <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
          <span class="text-xs font-semibold uppercase tracking-wide text-teal-400">
            {props.kind}
          </span>
          <span class="text-xs text-gray-500">
            {props.activeSubAgents}/{props.totalSubAgents} agents
          </span>
        </div>
        <Show when={props.description}>
          <p class="text-sm text-gray-300 break-words">{props.description}</p>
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

export function displayOrchestrationKind(kind: string): string {
  switch (kind) {
    case 'session_log_info':
    case 'session_log_warn':
    case 'session_log_error':
    case 'session_log_debug':
      return 'session log';
    case 'tool_started':
      return 'tool started';
    case 'tool_finished':
      return 'tool finished';
    default:
      return kind.replace(/_/g, ' ');
  }
}

function isSessionLogKind(kind: string): boolean {
  return (
    kind === 'session_log_info' ||
    kind === 'session_log_warn' ||
    kind === 'session_log_error' ||
    kind === 'session_log_debug'
  );
}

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
 * A log line, with each `model=<id>` said by the model's name (the one
 * mapping), its full id in the tooltip.
 */
function LogText(props: { text: string }): JSX.Element {
  const parts = () => props.text.split(/(?<=\bmodel=)([^\s,;]+)/);
  return (
    <For each={parts()}>
      {(part, index) =>
        index() % 2 === 1 && modelDisplayName(part) ? (
          <span title={part} data-model-id={part}>
            {modelDisplayName(part)}
          </span>
        ) : (
          part
        )
      }
    </For>
  );
}

/**
 * Activity card for orchestration REST API actions.
 *
 * Shows the action in the shared card header and keeps the body focused on
 * the human-readable description. Optionally shows the target session ID.
 */
export function OrchestrationActivityCard(props: OrchestrationActivityCardProps): JSX.Element {
  const displayKind = () => displayOrchestrationKind(props.kind);
  const title = () => `${displayKind()}: ${props.description}`;

  return (
    <ActivityCard
      type="orchestration"
      title={title()}
      senderName="Harbor"
      actionLabel={displayKind()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div class="min-w-0 space-y-2" data-testid="orchestration-card">
        <Show
          when={isSessionLogKind(props.kind)}
          fallback={<p class="text-sm text-gray-300 break-words">{props.description}</p>}
        >
          <pre
            class="max-h-80 min-w-0 overflow-auto whitespace-pre-wrap break-all rounded border border-white/10 bg-black/20 p-2 font-mono text-xs leading-relaxed text-gray-300"
            data-testid="session-log-message"
          >
            <LogText text={props.description} />
          </pre>
        </Show>
        <Show when={props.targetSessionId}>
          <div class="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-gray-500">
            <span>Target:</span>
            <span class="min-w-0 break-all font-mono text-amber-300/80">
              {props.targetSessionId}
            </span>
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

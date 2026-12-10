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
 * - SubAgent: indigo accent (text-[var(--lane-10)])
 * - Delegation: teal accent (text-[var(--lane-9)])
 * - Orchestration: amber accent (text-status-waiting-text)
 */

import { For, Show, type JSX } from 'solid-js';

import { ActivityCard } from './ActivityCard.js';
import { STATUS_DOT_CLASS, STATUS_TEXT_CLASS, statusTone } from '../common/status-tone.js';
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

/** A sub-agent's status in words, toned by the one status map (status-tone.ts). */
const SUB_AGENT_STATUS: Record<NonNullable<SubAgentActivityCardProps['status']>, string> = {
  spawned: 'Starting',
  running: 'Running',
  completed: 'Completed',
  failed: 'Failed',
};

/**
 * Activity card for sub-agent lifecycle events.
 *
 * The header names the sub-agent (its id); the body says its status once
 * (a dot and the word in the status tone), its event count, and the latest
 * activity unless that only repeats the status.
 */
export function SubAgentActivityCard(props: SubAgentActivityCardProps): JSX.Element {
  const status = () => props.status ?? 'spawned';
  const tone = () => statusTone(status() === 'spawned' ? 'starting' : status());
  const word = () => SUB_AGENT_STATUS[status()];
  const activity = () => {
    const text = props.latestActivity.trim();
    const bare = text
      .replace(/^status:\s*/i, '')
      .replace(/[.\u2026]+$/, '')
      .toLowerCase();
    return bare === status() || bare === word().toLowerCase() ? '' : text;
  };

  return (
    <ActivityCard
      type="sub-agent"
      title={props.subAgentId}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div class="min-w-0 space-y-1.5" data-testid="sub-agent-card">
        <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
          <span
            class={`inline-block size-2 flex-none rounded-full ${STATUS_DOT_CLASS[tone()]}`}
            aria-label={`Status: ${status()}`}
          />
          <span class={`font-medium ${STATUS_TEXT_CLASS[tone()]}`}>{word()}</span>
          <Show when={props.eventCount && props.eventCount > 0}>
            <span class="text-muted" aria-hidden="true">
              {'\u00B7'}
            </span>
            <span class="text-muted">{props.eventCount} events</span>
          </Show>
        </div>
        <Show when={activity()}>
          <p class="text-xs text-secondary break-words">{activity()}</p>
        </Show>
        <Show when={props.activityLines?.length}>
          <ul class="space-y-0.5 text-xs text-muted">
            <For each={props.activityLines}>{line => <li class="min-w-0 truncate">{line}</li>}</For>
          </ul>
        </Show>
        <Show when={props.onDrillDown}>
          <button
            class="mt-2 flex items-center gap-1.5 text-xs font-medium text-[var(--lane-10)] hover:text-[var(--lane-10)] bg-[var(--lane-10)]/10 hover:bg-[var(--lane-10)]/20 px-2 py-1 rounded transition-colors"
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
  // The header says the phase once (`Delegation · Started`); the body the
  // counts, the description and the progress.
  const title = () => props.kind.charAt(0).toUpperCase() + props.kind.slice(1);

  return (
    <ActivityCard
      type="delegation"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
    >
      <div class="min-w-0 space-y-2" data-testid="delegation-card">
        <Show when={props.description}>
          <p class="text-sm text-primary break-words">{props.description}</p>
        </Show>
        <p class="text-xs text-muted">
          {props.activeSubAgents}/{props.totalSubAgents} agents
        </p>
        {/* Progress bar */}
        <div class="h-1 w-full rounded-full bg-surface-hover overflow-hidden">
          <div
            class="h-full rounded-full bg-[var(--lane-9)] transition-all duration-slow"
            /* A mark: in a row after a pending fork it fades as a whole (FEED-40). */
            data-mark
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
          fallback={<p class="text-sm text-primary break-words">{props.description}</p>}
        >
          <pre
            class="max-h-80 min-w-0 overflow-auto whitespace-pre-wrap break-all rounded border border-bdr bg-surface-inset p-2 font-mono text-xs leading-relaxed text-secondary"
            data-testid="session-log-message"
          >
            <LogText text={props.description} />
          </pre>
        </Show>
        <Show when={props.targetSessionId}>
          <div class="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-muted">
            <span>Target:</span>
            <span class="min-w-0 break-all font-mono text-status-waiting-text">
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

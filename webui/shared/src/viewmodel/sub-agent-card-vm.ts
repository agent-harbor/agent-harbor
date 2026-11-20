/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sub-Agent Card ViewModel
 *
 * Tracks the state of a sub-agent by accumulating SubAgentEvent inner events.
 * Framework-free -- no SolidJS imports. Pure state management.
 *
 * The ViewModel is used by useActivityTimeline to convert streaming SSE
 * SubAgentEvents into a single, updateable ActivityCard per sub-agent.
 */

import type { SessionEvent } from '@agent-harbor/rest-client';
import { modelLabel } from '../lib/model-display-name.js';

// =============================================================================
// Types
// =============================================================================

export type SubAgentStatus = 'spawned' | 'running' | 'completed' | 'failed';

// =============================================================================
// Helper Functions (exported for unit testing)
// =============================================================================

/** Derive sub-agent status from its accumulated events */
export function deriveSubAgentStatus(events: SessionEvent[]): SubAgentStatus {
  if (events.length === 0) return 'spawned';
  const last = events[events.length - 1]!;
  if (last.type === 'status') {
    const status = (last as any).status;
    if (status === 'completed') return 'completed';
    if (status === 'failed' || status === 'cancelled') return 'failed';
  }
  return 'running';
}

/** Summarize the latest activity from inner events */
export function summarizeLatestActivity(events: SessionEvent[]): string {
  if (events.length === 0) return 'Starting...';
  const last = events[events.length - 1]!;
  switch (last.type) {
    case 'thinking':
      return `Thinking: ${truncate((last as any).thought, 60)}`;
    case 'tool_execution':
      return `Using: ${(last as any).tool_name ?? (last as any).toolName}`;
    case 'file_edit':
      return `Editing: ${(last as any).filePath ?? (last as any).file_path}`;
    case 'file_read':
      return `Reading: ${(last as any).filePath ?? (last as any).file_path}`;
    case 'user_input':
      return 'Received user input';
    case 'status':
      return `Status: ${(last as any).status}`;
    case 'llm_request':
      return `LLM: ${modelLabel((last as any).model) || 'model unknown'}`;
    default:
      return last.type.replace(/_/g, ' ');
  }
}

function truncate(s: string, max: number): string {
  if (typeof s !== 'string') return '';
  return s.length <= max ? s : s.slice(0, max) + '...';
}

/** Format activity lines for the card (like dashboard task cards: 3 lines) */
export function formatActivityLines(events: SessionEvent[]): string[] {
  // Take last 3 meaningful events, format each as a short line
  const meaningful = events.filter(e =>
    ['thinking', 'tool_execution', 'file_edit', 'file_read', 'llm_request'].includes(e.type),
  );
  const recent = meaningful.slice(-3);
  const lines = recent.map(e => summarizeLatestActivity([e]));
  // Pad to 3 lines
  while (lines.length < 3) lines.push('');
  return lines;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel that accumulates inner events for a single sub-agent.
 *
 * Each SSE SubAgentEvent carries one inner SessionEvent. This VM collects
 * them all and derives status, latest activity, and display lines.
 */
export class SubAgentCardVM {
  private _subAgentId: string;
  private _parentSessionId: string;
  private _events: SessionEvent[] = [];

  constructor(subAgentId: string, parentSessionId: string) {
    this._subAgentId = subAgentId;
    this._parentSessionId = parentSessionId;
  }

  /** Process a new inner event from the sub-agent */
  addEvent(event: SessionEvent): void {
    this._events.push(event);
  }

  get subAgentId(): string {
    return this._subAgentId;
  }
  get parentSessionId(): string {
    return this._parentSessionId;
  }
  get eventCount(): number {
    return this._events.length;
  }
  get status(): SubAgentStatus {
    return deriveSubAgentStatus(this._events);
  }
  get latestActivity(): string {
    return summarizeLatestActivity(this._events);
  }
  get activityLines(): string[] {
    return formatActivityLines(this._events);
  }
  get isActive(): boolean {
    return this.status === 'spawned' || this.status === 'running';
  }
  get allEvents(): SessionEvent[] {
    return this._events;
  }
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionGraph — Flat iteration-aware session listing.
 *
 * Renders the execution loop as a flat vertical list with fork/merge
 * markers. The spine (Manager → Impl → Supervisor → next Impl) is
 * left-aligned. Fork children (reviewers, coordinator) are indented
 * one level between fork-start and fork-end markers.
 *
 * No deep nesting — matches the actual execution loop structure.
 */

import { For, Show, type JSX } from 'solid-js';
import type { SessionInfo } from '~/viewmodel/session-breadcrumbs-vm';
import {
  layoutSessionGraph,
  ROW_HEIGHT,
  GRAPH_PADDING,
  type GraphRow,
} from '~/viewmodel/session-graph-vm';

// =============================================================================
// Props
// =============================================================================

export interface SessionGraphProps {
  sessions: SessionInfo[];
  currentSessionId: string;
  onNavigate: (sessionId: string) => void;
  onClose?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const ROLE_COLORS: Record<string, string> = {
  manager: '#c084fc',
  startup: '#60a5fa',
  implementation: '#22d3ee',
  coordinator: '#fb923c',
  reviewer: '#4ade80',
  supervisor: '#facc15',
  research: '#f472b6',
  planning: '#93c5fd',
  unknown: '#6b7280',
};

const ROLE_ABBR: Record<string, string> = {
  manager: 'MGR',
  startup: 'START',
  implementation: 'IMPL',
  coordinator: 'COORD',
  reviewer: 'REV',
  supervisor: 'SUP',
  research: 'RES',
  planning: 'PLAN',
  unknown: '',
};

const STATUS_DOT: Record<string, string> = {
  running: 'bg-cyan-400 animate-pulse',
  completed: 'bg-green-400',
  failed: 'bg-red-400',
  cancelled: 'bg-gray-500',
  queued: 'bg-gray-400',
  paused: 'bg-yellow-400',
};

// =============================================================================
// Sub-components
// =============================================================================

function SessionRow(props: { row: GraphRow; onNavigate: (id: string) => void }): JSX.Element {
  const r = props.row;
  const roleColor = () => ROLE_COLORS[r.role ?? 'unknown'] ?? ROLE_COLORS['unknown'];
  const roleAbbr = () => ROLE_ABBR[r.role ?? 'unknown'] ?? '';
  const statusDot = () => STATUS_DOT[r.status ?? ''] ?? 'bg-gray-500';
  const indent = () => (r.isForked ? 24 : 0);

  return (
    <button
      onClick={() => props.onNavigate(r.segmentIds?.[r.segmentIds.length - 1] ?? r.sessionId ?? '')}
      class={`
        flex items-center w-full text-left font-mono cursor-pointer
        transition-colors hover:bg-surface-hover/30
        ${r.isCurrent ? 'bg-cyan-500/8 text-cyan-300' : 'text-secondary'}
      `}
      style={{
        height: `${ROW_HEIGHT}px`,
        'padding-left': `${GRAPH_PADDING + indent()}px`,
        'padding-right': `${GRAPH_PADDING}px`,
      }}
      title={`${r.name} (${r.status ?? 'unknown'})${r.isMerge ? ` — merges: ${r.mergeParentNames?.join(', ')}` : ''}`}
      data-testid={`graph-node-${r.sessionId}`}
    >
      {/* Rail: continuous vertical line for fork items, dot for spine */}
      <span class="flex-shrink-0 flex items-center justify-center" style={{ width: '14px' }}>
        {r.isForked ? (
          <span class="w-px h-full bg-gray-600 absolute left-[15px] top-0 bottom-0" />
        ) : null}
        <span
          class={`relative z-10 ${r.isForked ? 'w-1 h-1 rounded-full bg-gray-500' : 'w-1.5 h-1.5 rounded-full bg-gray-400'}`}
        />
      </span>

      {/* Status dot */}
      <span class={`w-2 h-2 rounded-full flex-shrink-0 ml-1.5 mr-1.5 ${statusDot()}`} />

      {/* Role abbreviation */}
      <Show when={roleAbbr()}>
        <span class="text-[8px] font-bold w-9 flex-shrink-0" style={{ color: roleColor() }}>
          {roleAbbr()}
        </span>
      </Show>

      {/* Session name */}
      <span class={`text-[11px] truncate ${r.isCurrent ? 'font-medium' : ''}`}>{r.name}</span>

      {/* Compaction */}
      <Show when={(r.segmentCount ?? 1) > 1}>
        <span class="text-[8px] px-1 rounded bg-gray-700 text-gray-400 flex-shrink-0 ml-1">
          ×{r.segmentCount}
        </span>
      </Show>

      {/* Merge */}
      <Show when={r.isMerge}>
        <span class="text-[8px] text-yellow-400/70 flex-shrink-0 ml-1">
          ⟨{r.mergeParentNames?.length}⟩
        </span>
      </Show>

      {/* Current */}
      <Show when={r.isCurrent}>
        <span class="text-cyan-400 text-[8px] flex-shrink-0 ml-1">◄</span>
      </Show>
    </button>
  );
}

function ForkMarker(props: { kind: 'start' | 'end'; count?: number }): JSX.Element {
  return (
    <div
      class="flex items-center text-gray-600 select-none"
      style={{
        height: `${Math.round(ROW_HEIGHT * 0.6)}px`,
        'padding-left': `${GRAPH_PADDING}px`,
      }}
    >
      <span class="text-[9px] mr-1.5">{props.kind === 'start' ? '┬' : '┴'}</span>
      <div class="flex-1 h-px bg-gray-700/50" />
      <Show when={props.kind === 'start' && props.count}>
        <span class="text-[8px] text-muted ml-1.5 mr-2">{props.count} parallel</span>
      </Show>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

export function SessionGraph(props: SessionGraphProps): JSX.Element {
  const layout = () => layoutSessionGraph(props.sessions, props.currentSessionId);

  return (
    <div
      class="relative bg-surface-page border border-default rounded-lg overflow-auto"
      style={{ 'max-height': '80vh', 'min-height': '60px' }}
      data-testid="session-graph"
    >
      {/* Header */}
      <div class="sticky top-0 z-10 flex items-center justify-between px-3 py-1.5 bg-surface-page/95 backdrop-blur border-b border-white/[0.06]">
        <div class="flex items-center gap-2">
          <span class="text-[10px] font-bold uppercase tracking-wider text-muted">
            Session Graph
          </span>
          <span class="text-[10px] text-muted font-mono">{props.sessions.length} sessions</span>
        </div>
        <Show when={props.onClose}>
          <button
            onClick={() => props.onClose?.()}
            class="text-muted hover:text-primary text-xs cursor-pointer px-1 rounded hover:bg-surface-hover transition-colors"
          >
            ✕
          </button>
        </Show>
      </div>

      {/* Rows */}
      <div class="py-0.5">
        <For each={layout().rows}>
          {row => (
            <Show
              when={row.kind === 'node'}
              fallback={
                <ForkMarker
                  kind={row.kind === 'fork-start' ? 'start' : 'end'}
                  {...(row.forkCount ? { count: row.forkCount } : {})}
                />
              }
            >
              <SessionRow row={row} onNavigate={props.onNavigate} />
            </Show>
          )}
        </For>
      </div>

      <Show when={props.sessions.length === 0}>
        <div class="flex items-center justify-center py-6 text-sm text-muted">No sessions yet</div>
      </Show>
    </div>
  );
}

export default SessionGraph;

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionGraph — Flat iteration-aware session listing.
 *
 * Spine (Manager → Impl → Supervisor) is left-aligned.
 * Fork children (reviewers) between ┬/┴ markers with a continuous
 * vertical rail on the left connecting them.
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

const STATUS_COLORS: Record<string, string> = {
  running: '#22d3ee',
  completed: '#4ade80',
  failed: '#f87171',
  cancelled: '#6b7280',
  queued: '#9ca3af',
  paused: '#facc15',
};

const RAIL_X = GRAPH_PADDING + 7;

// =============================================================================
// Sub-components
// =============================================================================

function SessionRow(props: { row: GraphRow; onNavigate: (id: string) => void }): JSX.Element {
  const r = props.row;
  const roleColor = () => ROLE_COLORS[r.role ?? 'unknown'] ?? ROLE_COLORS['unknown'];
  const roleAbbr = () => ROLE_ABBR[r.role ?? 'unknown'] ?? '';
  const statusColor = () => STATUS_COLORS[r.status ?? ''] ?? '#6b7280';
  const isRunning = () => r.status === 'running';

  return (
    <button
      onClick={() => props.onNavigate(r.segmentIds?.[r.segmentIds.length - 1] ?? r.sessionId ?? '')}
      class={`
        relative flex items-center w-full text-left font-mono cursor-pointer
        transition-colors hover:bg-surface-hover/30
        ${r.isCurrent ? 'bg-cyan-500/8 text-cyan-300' : 'text-secondary'}
      `}
      style={{
        height: `${ROW_HEIGHT}px`,
        'padding-left': `${r.isForked ? 28 : GRAPH_PADDING}px`,
        'padding-right': `${GRAPH_PADDING}px`,
      }}
      title={`${r.name} (${r.status ?? 'unknown'})${r.isMerge ? ` — merges: ${r.mergeParentNames?.join(', ')}` : ''}`}
      data-testid={`graph-node-${r.sessionId}`}
    >
      {/* Spine rail: vertical line connecting spine nodes */}
      {!r.isForked && (
        <span class="absolute top-0 bottom-0 w-px bg-gray-800" style={{ left: `${RAIL_X}px` }} />
      )}
      {/* Fork rail: continuous vertical line for fork children */}
      {r.isForked && (
        <span
          class="absolute top-0 bottom-0 w-px bg-gray-600"
          style={{ left: `${RAIL_X + 14}px` }}
        />
      )}

      {/* Status dot */}
      <span
        class={`w-2 h-2 rounded-full flex-shrink-0 mr-2 ${isRunning() ? 'animate-pulse' : ''}`}
        style={{ background: statusColor() }}
      />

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
  const h = Math.round(ROW_HEIGHT * 0.4);
  const isStart = () => props.kind === 'start';

  return (
    <div class="relative" style={{ height: `${h}px` }}>
      {/* Spine rail continues through */}
      <span class="absolute top-0 bottom-0 w-px bg-gray-800" style={{ left: `${RAIL_X}px` }} />
      {/* Fork rail continues through */}
      <span class="absolute top-0 bottom-0 w-px bg-gray-600" style={{ left: `${RAIL_X + 14}px` }} />
      {/* Horizontal stub connecting spine to fork rail */}
      <span
        class="absolute h-px bg-gray-600"
        style={{
          left: `${RAIL_X}px`,
          width: '14px',
          top: isStart() ? `${h - 1}px` : '0px',
        }}
      />
      {/* Label */}
      <Show when={isStart() && props.count}>
        <span
          class="absolute text-[8px] text-muted font-mono"
          style={{ left: `${RAIL_X + 20}px`, top: '0px' }}
        >
          {props.count} parallel
        </span>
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

      {/* Graph area */}
      <div class="relative">
        {/* Rows — each row draws its own rail segment via CSS */}
        <div class="relative py-1">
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
      </div>

      <Show when={props.sessions.length === 0}>
        <div class="flex items-center justify-center py-6 text-sm text-muted">No sessions yet</div>
      </Show>
    </div>
  );
}

export default SessionGraph;

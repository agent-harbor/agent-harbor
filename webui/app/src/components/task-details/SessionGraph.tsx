/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionGraph — git-log style visual DAG of agent sessions.
 *
 * Layout: narrow rail area (left) with dots + connection lines,
 * session labels (right) — edges never overlap text.
 * Each row is a single compact line (~28px).
 */

import { For, Show, type JSX } from 'solid-js';
import type { SessionInfo } from '~/viewmodel/session-breadcrumbs-vm';
import {
  layoutSessionGraph,
  edgePath,
  graphDimensions,
  laneX,
  rowY,
  labelX,
  GRAPH_PADDING,
  ROW_HEIGHT,
  DOT_RADIUS,
  type SessionGraphLayout,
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

const STATUS_FILL: Record<string, string> = {
  running: '#22d3ee',
  completed: '#4ade80',
  failed: '#f87171',
  cancelled: '#6b7280',
  queued: '#9ca3af',
  paused: '#facc15',
};

const LABEL_WIDTH = 500;

// =============================================================================
// Component
// =============================================================================

export function SessionGraph(props: SessionGraphProps): JSX.Element {
  const layout = (): SessionGraphLayout =>
    layoutSessionGraph(props.sessions, props.currentSessionId);

  const dims = () => graphDimensions(layout(), LABEL_WIDTH);
  const labX = () => labelX(layout().laneCount);

  return (
    <div
      class="relative bg-surface-page border border-default rounded-lg overflow-auto"
      style={{ 'max-height': '80vh', 'min-height': '200px' }}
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

      {/* Graph */}
      <div
        class="relative"
        style={{
          width: `${Math.max(dims().width, 300)}px`,
          height: `${Math.max(dims().height, 100)}px`,
        }}
      >
        <svg
          class="absolute inset-0"
          width={Math.max(dims().width, 300)}
          height={Math.max(dims().height, 100)}
        >
          {/* Edge lines — drawn in the rail area, never crossing labels */}
          <For each={layout().edges}>
            {edge => (
              <path
                d={edgePath(edge)}
                fill="none"
                stroke={edge.type === 'merge' ? '#facc1560' : '#374151'}
                stroke-width={edge.type === 'merge' ? 1 : 1.5}
                stroke-dasharray={edge.type === 'merge' ? '3 2' : 'none'}
              />
            )}
          </For>

          {/* Node dots in the rail */}
          <For each={layout().nodes}>
            {node => {
              const cx = laneX(node.lane);
              const cy = rowY(node.row);
              const color = ROLE_COLORS[node.role ?? 'unknown'] ?? ROLE_COLORS['unknown'];
              const isRunning = node.status === 'running';

              return (
                <>
                  {/* Outer ring for current session */}
                  <Show when={node.isCurrent}>
                    <circle
                      cx={cx}
                      cy={cy}
                      r={DOT_RADIUS + 2}
                      fill="none"
                      stroke="#22d3ee"
                      stroke-width="1"
                      opacity="0.5"
                    />
                  </Show>
                  {/* Main dot */}
                  <circle
                    cx={cx}
                    cy={cy}
                    r={DOT_RADIUS}
                    fill={STATUS_FILL[node.status ?? ''] ?? color}
                    class={isRunning ? 'animate-pulse' : ''}
                  />
                  {/* Merge diamond overlay */}
                  <Show when={node.isMerge}>
                    <rect
                      x={cx - 2}
                      y={cy - 2}
                      width={4}
                      height={4}
                      fill="#facc15"
                      transform={`rotate(45 ${cx} ${cy})`}
                    />
                  </Show>
                </>
              );
            }}
          </For>
        </svg>

        {/* Labels — positioned after the rail, clickable */}
        <For each={layout().nodes}>
          {node => {
            const roleColor = ROLE_COLORS[node.role ?? 'unknown'] ?? ROLE_COLORS['unknown'];
            const roleAbbr = ROLE_ABBR[node.role ?? 'unknown'] ?? '';

            return (
              <button
                onClick={() =>
                  props.onNavigate(node.segmentIds[node.segmentIds.length - 1] ?? node.sessionId)
                }
                class={`
                  absolute flex items-center gap-1.5 h-[${ROW_HEIGHT}px]
                  text-[11px] font-mono cursor-pointer
                  hover:text-heading transition-colors
                  ${node.isCurrent ? 'text-cyan-300 font-medium' : 'text-secondary'}
                `}
                style={{
                  left: `${labX()}px`,
                  top: `${GRAPH_PADDING + node.row * ROW_HEIGHT}px`,
                  height: `${ROW_HEIGHT}px`,
                  'line-height': `${ROW_HEIGHT}px`,
                }}
                title={`${node.name} (${node.status ?? 'unknown'})${node.isMerge ? ` — merges: ${node.mergeParentNames.join(', ')}` : ''}`}
                data-testid={`graph-node-${node.sessionId}`}
              >
                {/* Role abbreviation */}
                <Show when={roleAbbr}>
                  <span
                    class="text-[8px] font-bold w-8 text-right flex-shrink-0"
                    style={{ color: roleColor }}
                  >
                    {roleAbbr}
                  </span>
                </Show>

                {/* Session name */}
                <span class="truncate">{node.name}</span>

                {/* Compaction count */}
                <Show when={node.segmentCount > 1}>
                  <span class="text-[8px] px-1 rounded bg-gray-700 text-gray-400 flex-shrink-0">
                    ×{node.segmentCount}
                  </span>
                </Show>

                {/* Merge indicator */}
                <Show when={node.isMerge}>
                  <span class="text-[8px] text-yellow-400/70 flex-shrink-0">
                    ⟨{node.mergeParentNames.length}⟩
                  </span>
                </Show>
              </button>
            );
          }}
        </For>
      </div>

      <Show when={props.sessions.length === 0}>
        <div class="flex items-center justify-center py-8 text-sm text-muted">No sessions yet</div>
      </Show>
    </div>
  );
}

export default SessionGraph;

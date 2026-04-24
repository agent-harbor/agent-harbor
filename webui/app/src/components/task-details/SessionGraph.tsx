/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionGraph — Flat iteration-aware session listing.
 *
 * Spine (Manager → Impl → Supervisor) left-aligned.
 * Fork children (reviewers) indented with continuous vertical rail.
 * Compact 24px rows, 12px spacing (design system gap-3).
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

/** Spine rail X position */
const SPINE_X = GRAPH_PADDING + 6;
/** Fork rail X position (indented from spine) */
const FORK_X = SPINE_X + 16;
/** Fork indent for content */
const FORK_INDENT = FORK_X + 10;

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
        transition-colors
        ${r.isCurrent ? 'bg-cyan-400/10 text-cyan-200' : 'text-secondary hover:bg-surface-hover/30'}
      `}
      style={{
        height: `${ROW_HEIGHT}px`,
        'padding-left': `${r.isForked ? FORK_INDENT : SPINE_X + 10}px`,
        'padding-right': `${GRAPH_PADDING}px`,
      }}
      title={`${r.name} (${r.status ?? 'unknown'})${r.isMerge ? ` — merges: ${r.mergeParentNames?.join(', ')}` : ''}`}
      data-testid={`graph-node-${r.sessionId}`}
    >
      {/* Current session indicator — left accent bar */}
      {r.isCurrent && <span class="absolute left-0 top-1 bottom-1 w-[3px] rounded-r bg-cyan-400" />}

      {/* Spine rail — always visible for continuity */}
      <span class="absolute top-0 bottom-0 w-px bg-gray-700" style={{ left: `${SPINE_X}px` }} />

      {/* Fork rail — secondary vertical line through fork children */}
      {r.isForked && (
        <span class="absolute top-0 bottom-0 w-px bg-gray-500" style={{ left: `${FORK_X}px` }} />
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
      <span class={`text-[11px] truncate flex-1 min-w-0 ${r.isCurrent ? 'font-medium' : ''}`}>
        {r.name}
      </span>

      {/* Compaction */}
      <Show when={(r.segmentCount ?? 1) > 1}>
        <span class="text-[8px] px-1 rounded bg-gray-700 text-gray-400 flex-shrink-0 ml-1">
          ×{r.segmentCount}
        </span>
      </Show>

      {/* Merge */}
      <Show when={r.isMerge}>
        <span class="text-[8px] text-yellow-400/80 flex-shrink-0 ml-1 font-bold">
          ⟨{r.mergeParentNames?.length}⟩
        </span>
      </Show>

      {/* "Viewing" indicator for current session */}
      <Show when={r.isCurrent}>
        <span class="text-[7px] text-cyan-400/80 flex-shrink-0 ml-1 uppercase tracking-wider">
          viewing
        </span>
      </Show>
    </button>
  );
}

function ForkMarker(props: { kind: 'start' | 'end'; count?: number }): JSX.Element {
  const h = 12; // Consistent with design system gap-3
  const isStart = () => props.kind === 'start';

  return (
    <div class="relative" style={{ height: `${h}px` }}>
      {/* Spine rail continues through */}
      <span class="absolute top-0 bottom-0 w-px bg-gray-700" style={{ left: `${SPINE_X}px` }} />
      {/* Fork rail — runs top-to-bottom for start, only top half for end (terminates) */}
      <span
        class="absolute w-px bg-gray-500"
        style={{
          left: `${FORK_X}px`,
          top: '0px',
          bottom: isStart() ? '0px' : `${Math.floor(h / 2)}px`,
        }}
      />
      {/* Horizontal connector: spine → fork */}
      <span
        class="absolute h-px bg-gray-500"
        style={{
          left: `${SPINE_X}px`,
          width: `${FORK_X - SPINE_X}px`,
          top: isStart() ? `${h - 1}px` : `${Math.ceil(h / 2)}px`,
        }}
      />
      {/* Label */}
      <Show when={isStart() && props.count}>
        <span
          class="absolute text-[8px] text-gray-500 font-mono"
          style={{ left: `${FORK_X + 8}px`, top: '0px', 'line-height': `${h}px` }}
        >
          {props.count} parallel
        </span>
      </Show>
    </div>
  );
}

// =============================================================================
// Internal: single-branch graph rows
// =============================================================================

function GraphRows(props: { rows: GraphRow[]; onNavigate: (id: string) => void }): JSX.Element {
  return (
    <div class="pt-1 pb-2">
      <For each={props.rows}>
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
  );
}

// =============================================================================
// Parallel branch detection
// =============================================================================

/**
 * Detect parallel independent branches.
 *
 * Two patterns:
 * 1. Shared root: one Manager spawns multiple children with sub-trees
 * 2. Independent roots: multiple roots each with their own sub-trees
 *    (e.g., each agent runs its own Manager)
 */
function detectParallelBranches(sessions: SessionInfo[]): {
  shared: SessionInfo[];
  branches: Array<{ root: SessionInfo; sessions: SessionInfo[] }>;
} | null {
  const normalized = sessions.map(s => ({
    ...s,
    parentIds: s.parentIds && s.parentIds.length > 0 ? s.parentIds : s.parentId ? [s.parentId] : [],
  }));

  const roots = normalized.filter(s => (s.parentIds?.length ?? 0) === 0 && !s.continuesFrom);

  // Pattern 2: Multiple independent roots (each agent has own Manager)
  if (roots.length >= 2) {
    const branches: Array<{ root: SessionInfo; sessions: SessionInfo[] }> = [];
    const usedIds = new Set<string>();

    for (const root of roots) {
      const branchSessions: SessionInfo[] = [root];
      usedIds.add(root.id);
      const queue = [root.id];
      while (queue.length > 0) {
        const pid = queue.shift()!;
        for (const s of normalized) {
          if (!usedIds.has(s.id) && (s.parentIds?.includes(pid) || s.continuesFrom === pid)) {
            branchSessions.push(s);
            usedIds.add(s.id);
            queue.push(s.id);
          }
        }
      }
      branches.push({ root, sessions: branchSessions });
    }

    if (branches.length >= 2) return { shared: [], branches };
  }

  // Pattern 1: Shared root with multiple children having sub-trees
  if (roots.length !== 1) return null;
  const root = roots[0]!;

  const children = normalized.filter(s => s.parentIds?.includes(root.id) && !s.continuesFrom);
  if (children.length < 2) return null;

  const childrenWithSubTrees = children.filter(child => {
    return normalized.some(s => s.parentIds?.includes(child.id) && s.id !== child.id);
  });

  if (childrenWithSubTrees.length < 2) return null;

  const branches: Array<{ root: SessionInfo; sessions: SessionInfo[] }> = [];
  const usedIds = new Set<string>([root.id]);

  for (const branchRoot of childrenWithSubTrees) {
    const branchSessions: SessionInfo[] = [branchRoot];
    usedIds.add(branchRoot.id);
    const queue = [branchRoot.id];
    while (queue.length > 0) {
      const pid = queue.shift()!;
      for (const s of normalized) {
        if (!usedIds.has(s.id) && (s.parentIds?.includes(pid) || s.continuesFrom === pid)) {
          branchSessions.push(s);
          usedIds.add(s.id);
          queue.push(s.id);
        }
      }
    }
    branches.push({ root: branchRoot, sessions: branchSessions });
  }

  const leafChildren = children.filter(c => !childrenWithSubTrees.includes(c));
  for (const leaf of leafChildren) {
    branches.push({ root: leaf, sessions: [leaf] });
    usedIds.add(leaf.id);
  }

  return { shared: [root], branches };
}

// =============================================================================
// Component
// =============================================================================

export function SessionGraph(props: SessionGraphProps): JSX.Element {
  const layout = () => layoutSessionGraph(props.sessions, props.currentSessionId);

  // Check for parallel independent branches
  const parallel = () => detectParallelBranches(props.sessions);
  const isParallel = () => parallel() !== null;

  return (
    <div
      class="relative bg-surface-page border border-default rounded-lg overflow-auto"
      style={{ 'max-height': '80vh' }}
      data-testid="session-graph"
    >
      {/* Header */}
      <div class="sticky top-0 z-10 flex items-center justify-between px-3 py-1.5 bg-surface-page border-b border-default">
        <span class="text-[10px] font-bold uppercase tracking-wider text-muted">Session Graph</span>
        <div class="flex items-center gap-2">
          <span class="text-[10px] text-muted font-mono">{props.sessions.length}</span>
          <Show when={isParallel()}>
            <span class="text-[8px] px-1 rounded bg-yellow-500/15 text-yellow-400">
              {parallel()!.branches.length} parallel
            </span>
          </Show>
          <Show when={props.onClose}>
            <button
              onClick={() => props.onClose?.()}
              class="text-muted hover:text-primary text-xs cursor-pointer px-1 rounded hover:bg-surface-hover transition-colors"
            >
              ✕
            </button>
          </Show>
        </div>
      </div>

      {/* Parallel layout: shared root + side-by-side branches */}
      <Show when={isParallel()}>
        {/* Shared root */}
        <GraphRows
          rows={layoutSessionGraph(parallel()!.shared, props.currentSessionId).rows}
          onNavigate={props.onNavigate}
        />

        {/* Side-by-side branches */}
        <div class="flex border-t border-default">
          <For each={parallel()!.branches}>
            {(branch, idx) => (
              <div class={`flex-1 min-w-0 ${idx() > 0 ? 'border-l border-default' : ''}`}>
                {/* Branch header */}
                <div class="px-2 py-1 border-b border-white/[0.04]">
                  <span class="text-[9px] font-bold text-muted uppercase tracking-wider">
                    {branch.root.name}
                  </span>
                </div>
                {/* Branch graph */}
                <GraphRows
                  rows={layoutSessionGraph(branch.sessions, props.currentSessionId).rows}
                  onNavigate={props.onNavigate}
                />
              </div>
            )}
          </For>
        </div>
      </Show>

      {/* Single-branch layout (normal case) */}
      <Show when={!isParallel()}>
        <GraphRows rows={layout().rows} onNavigate={props.onNavigate} />
      </Show>

      <Show when={props.sessions.length === 0}>
        <div class="flex items-center justify-center py-6 text-sm text-muted">No sessions yet</div>
      </Show>
    </div>
  );
}

export default SessionGraph;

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
import type { SessionInfo } from '../../viewmodel/session-breadcrumbs-vm.js';
import {
  layoutSessionGraph,
  ROW_HEIGHT,
  GRAPH_PADDING,
  type GraphRow,
} from '../../viewmodel/session-graph-vm.js';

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

/**
 * A role's tag: one of the shared status chips (its tone reaches AA in both
 * themes; the former hex colours stayed pale on white).
 */
const ROLE_CHIP: Record<string, string> = {
  manager: 'chip-queued',
  implementation: 'chip-active',
  coordinator: 'chip-warning',
  reviewer: 'chip-success',
  supervisor: 'chip-waiting',
  research: 'chip-error',
  planning: 'chip-brand',
  unknown: 'chip-neutral',
};

const ROLE_ABBR: Record<string, string> = {
  manager: 'MGR',
  implementation: 'IMPL',
  coordinator: 'COORD',
  reviewer: 'REV',
  supervisor: 'SUP',
  research: 'RES',
  planning: 'PLAN',
  unknown: '',
};

/** A status dot's colour: the status tokens (they follow the theme). */
const STATUS_COLORS: Record<string, string> = {
  running: 'var(--status-active)',
  completed: 'var(--status-success)',
  failed: 'var(--status-error)',
  cancelled: 'var(--status-skipped)',
  queued: 'var(--status-queued)',
  paused: 'var(--status-paused)',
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
  const roleChip = () => ROLE_CHIP[r.role ?? 'unknown'] ?? ROLE_CHIP['unknown'];
  const roleAbbr = () => ROLE_ABBR[r.role ?? 'unknown'] ?? '';
  const statusColor = () => STATUS_COLORS[r.status ?? ''] ?? 'var(--status-skipped)';
  const isRunning = () => r.status === 'running';

  // The shared popup row (.popup-item: 13 px sans, the hover fill; the current
  // session is aria-current, with a leading brand bar), indented by the tree.
  return (
    <button
      onClick={() => props.onNavigate(r.segmentIds?.[r.segmentIds.length - 1] ?? r.sessionId ?? '')}
      class="popup-item relative cursor-pointer rounded-none"
      aria-current={r.isCurrent ? 'true' : undefined}
      style={{
        height: `${ROW_HEIGHT}px`,
        'padding-left': `${r.isForked ? FORK_INDENT : SPINE_X + 10}px`,
        'padding-right': `${GRAPH_PADDING}px`,
      }}
      title={`${r.name} (${r.status ?? 'unknown'})${r.isMerge ? ` — merges: ${r.mergeParentNames?.join(', ')}` : ''}`}
      data-testid={`graph-node-${r.sessionId}`}
    >
      {/* Current session indicator — left accent bar */}
      {r.isCurrent && (
        <span class="absolute left-0 top-1 bottom-1 w-[3px] rounded-r bg-brand-primary" />
      )}

      {/* Spine rail — always visible for continuity */}
      <span class="absolute top-0 bottom-0 w-px bg-bdr-subtle" style={{ left: `${SPINE_X}px` }} />

      {/* Fork rail — secondary vertical line through fork children */}
      {r.isForked && (
        <span
          class="absolute top-0 bottom-0 w-px bg-bdr-interactive"
          style={{ left: `${FORK_X}px` }}
        />
      )}

      {/* Status dot */}
      <span
        class={`h-2 w-2 flex-shrink-0 rounded-full ${isRunning() ? 'animate-pulse' : ''}`}
        style={{ background: statusColor() }}
      />

      {/* Role abbreviation */}
      <Show when={roleAbbr()}>
        <span class={`chip ${roleChip()} min-w-[2.75rem] justify-center`}>{roleAbbr()}</span>
      </Show>

      {/* Session name */}
      <span class={`min-w-0 flex-1 truncate ${r.isCurrent ? 'font-medium text-heading' : ''}`}>
        {r.name}
      </span>

      {/* Compaction */}
      <Show when={(r.segmentCount ?? 1) > 1}>
        <span class="chip chip-neutral">×{r.segmentCount}</span>
      </Show>

      {/* Merge */}
      <Show when={r.isMerge}>
        <span class="chip chip-waiting">⟨{r.mergeParentNames?.length}⟩</span>
      </Show>

      {/* "Viewing" indicator for current session */}
      <Show when={r.isCurrent}>
        <span class="popup-item-meta flex-shrink-0">Viewing</span>
      </Show>
    </button>
  );
}

function ForkMarker(props: { kind: 'start' | 'end'; count?: number }): JSX.Element {
  const h = 16; // Room for the 11 px "N parallel" label
  const isStart = () => props.kind === 'start';

  return (
    <div class="relative" style={{ height: `${h}px` }}>
      {/* Spine rail continues through */}
      <span class="absolute top-0 bottom-0 w-px bg-bdr-subtle" style={{ left: `${SPINE_X}px` }} />
      {/* Fork rail — runs top-to-bottom for start, only top half for end (terminates) */}
      <span
        class="absolute w-px bg-bdr-interactive"
        style={{
          left: `${FORK_X}px`,
          top: '0px',
          bottom: isStart() ? '0px' : `${Math.floor(h / 2)}px`,
        }}
      />
      {/* Horizontal connector: spine → fork */}
      <span
        class="absolute h-px bg-bdr-interactive"
        style={{
          left: `${SPINE_X}px`,
          width: `${FORK_X - SPINE_X}px`,
          top: isStart() ? `${h - 1}px` : `${Math.ceil(h / 2)}px`,
        }}
      />
      {/* Label */}
      <Show when={isStart() && props.count}>
        <span
          class="absolute text-[11px] text-muted"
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
    <div class="popup-scroll relative" style={{ 'max-height': '70vh' }} data-testid="session-graph">
      {/* Header */}
      {/* The popups' group label (11 px uppercase), on the popup fill. */}
      <div class="sticky top-0 z-10 flex items-center justify-between border-b border-bdr-subtle bg-surface-popup pr-1.5">
        <span class="popup-section-label pb-2">
          Sessions <span class="tabular-nums">{props.sessions.length}</span>
        </span>
        <div class="flex items-center gap-2">
          <Show when={isParallel()}>
            <span class="chip chip-waiting">{parallel()!.branches.length} parallel</span>
          </Show>
          <Show when={props.onClose}>
            <button
              onClick={() => props.onClose?.()}
              class="flex h-6 w-6 cursor-pointer items-center justify-center rounded-md text-xs text-muted transition-colors hover:bg-surface-hover hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60"
              aria-label="Close"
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
        <div class="flex border-t border-bdr-subtle">
          <For each={parallel()!.branches}>
            {(branch, idx) => (
              <div class={`flex-1 min-w-0 ${idx() > 0 ? 'border-l border-bdr-subtle' : ''}`}>
                {/* Branch header */}
                <div class="popup-section-label truncate border-b border-bdr-subtle pb-1.5">
                  {branch.root.name}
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

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionGraph — directory-tree style session listing.
 *
 * Renders sessions as a tree (like `tree` command) with ├──, └──, │
 * connectors. Siblings listed vertically under their parent.
 * No cascading horizontal lanes — just clean indentation.
 */

import { For, Show, type JSX } from 'solid-js';
import type { SessionInfo } from '~/viewmodel/session-breadcrumbs-vm';
import {
  layoutSessionTree,
  INDENT_WIDTH,
  ROW_HEIGHT,
  TREE_PADDING,
  type TreeNode,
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

/** Tree connector characters rendered with CSS */
function TreeConnectors(props: { node: TreeNode }): JSX.Element {
  const depth = () => props.node.depth;

  return (
    <span
      class="inline-flex items-center flex-shrink-0 text-gray-600 select-none"
      style={{ width: `${depth() * INDENT_WIDTH}px` }}
    >
      {/* Ancestor vertical lines */}
      <For each={props.node.ancestorHasMore}>
        {hasMore => (
          <span class="inline-block text-center" style={{ width: `${INDENT_WIDTH}px` }}>
            {hasMore ? '│' : ' '}
          </span>
        )}
      </For>
    </span>
  );
}

/** Branch connector (├── or └──) */
function BranchConnector(props: { connector: TreeNode['connector'] }): JSX.Element {
  return (
    <Show when={props.connector !== 'root'}>
      <span
        class="inline-flex items-center text-gray-600 select-none flex-shrink-0"
        style={{ width: `${INDENT_WIDTH}px` }}
      >
        {props.connector === 'last-child' ? '└─' : '├─'}
      </span>
    </Show>
  );
}

/** A single tree row */
function TreeRow(props: { node: TreeNode; onNavigate: (id: string) => void }): JSX.Element {
  const roleColor = () => ROLE_COLORS[props.node.role ?? 'unknown'] ?? ROLE_COLORS['unknown'];
  const roleAbbr = () => ROLE_ABBR[props.node.role ?? 'unknown'] ?? '';
  const statusDot = () => STATUS_DOT[props.node.status ?? ''] ?? 'bg-gray-500';

  return (
    <button
      onClick={() =>
        props.onNavigate(
          props.node.segmentIds[props.node.segmentIds.length - 1] ?? props.node.sessionId,
        )
      }
      class={`
        flex items-center w-full text-left font-mono cursor-pointer
        transition-colors hover:bg-surface-hover/30
        ${props.node.isCurrent ? 'bg-cyan-500/8 text-cyan-300' : 'text-secondary'}
      `}
      style={{
        height: `${ROW_HEIGHT}px`,
        'padding-left': `${TREE_PADDING}px`,
        'padding-right': `${TREE_PADDING}px`,
      }}
      title={`${props.node.name} (${props.node.status ?? 'unknown'})${
        props.node.isMerge ? ` — merges: ${props.node.mergeParentNames.join(', ')}` : ''
      }`}
      data-testid={`graph-node-${props.node.sessionId}`}
    >
      {/* Tree structure lines */}
      <TreeConnectors node={props.node} />
      <BranchConnector connector={props.node.connector} />

      {/* Status dot */}
      <span class={`w-2 h-2 rounded-full flex-shrink-0 mx-1 ${statusDot()}`} />

      {/* Role abbreviation */}
      <Show when={roleAbbr()}>
        <span class="text-[8px] font-bold w-8 flex-shrink-0" style={{ color: roleColor() }}>
          {roleAbbr()}
        </span>
      </Show>

      {/* Session name */}
      <span class={`text-[11px] truncate ${props.node.isCurrent ? 'font-medium' : ''}`}>
        {props.node.name}
      </span>

      {/* Compaction count */}
      <Show when={props.node.segmentCount > 1}>
        <span class="text-[8px] px-1 rounded bg-gray-700 text-gray-400 flex-shrink-0 ml-1">
          ×{props.node.segmentCount}
        </span>
      </Show>

      {/* Merge indicator */}
      <Show when={props.node.isMerge}>
        <span class="text-[8px] text-yellow-400/70 flex-shrink-0 ml-1">
          ⟨{props.node.mergeParentNames.length}⟩
        </span>
      </Show>

      {/* Current indicator */}
      <Show when={props.node.isCurrent}>
        <span class="text-cyan-400 text-[8px] flex-shrink-0 ml-1">◄</span>
      </Show>
    </button>
  );
}

// =============================================================================
// Component
// =============================================================================

export function SessionGraph(props: SessionGraphProps): JSX.Element {
  const tree = () => layoutSessionTree(props.sessions, props.currentSessionId);

  return (
    <div
      class="relative bg-surface-page border border-default rounded-lg overflow-auto"
      style={{ 'max-height': '80vh', 'min-height': '100px' }}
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

      {/* Tree listing */}
      <div class="py-1">
        <For each={tree().nodes}>
          {node => <TreeRow node={node} onNavigate={props.onNavigate} />}
        </For>
      </div>

      <Show when={props.sessions.length === 0}>
        <div class="flex items-center justify-center py-8 text-sm text-muted">No sessions yet</div>
      </Show>
    </div>
  );
}

export default SessionGraph;

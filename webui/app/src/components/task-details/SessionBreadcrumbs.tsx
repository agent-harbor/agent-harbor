/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionBreadcrumbs -- Session graph navigation for task details.
 *
 * Displays a breadcrumb bar with the canonical path from root to current
 * session, plus a dropdown "Session Navigator" that shows the full DAG
 * of sessions grouped by role.
 *
 * Sessions form a DAG: branching, merging, compaction continuations,
 * and parallel roots are all supported.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import type {
  SessionGraphData,
  SessionGraphGroup,
  CollapsedSession,
  SessionRole,
} from '~/viewmodel/session-breadcrumbs-vm';

// =============================================================================
// Types
// =============================================================================

export interface SessionPathEntry {
  id: string;
  name: string;
  isActive?: boolean;
  compactionSegment?: string;
}

export interface SiblingSession {
  id: string;
  name: string;
}

export interface SessionBreadcrumbsProps {
  workspaceName: string;
  sessionPath: SessionPathEntry[];
  /** Full session graph for the navigator dropdown. */
  sessionGraph?: SessionGraphData;
  /** @deprecated Use sessionGraph. Legacy flat sibling list. */
  siblings?: SiblingSession[];
  /** Currently active session ID (for highlighting in dropdown). */
  currentSessionId?: string;
  onNavigate: (sessionId: string) => void;
  onWorkspaceClick: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const ROLE_ICONS: Record<SessionRole | 'unknown', string> = {
  manager: '◆',
  startup: '▶',
  implementation: '⚙',
  coordinator: '◈',
  reviewer: '⊘',
  supervisor: '★',
  research: '◎',
  planning: '▤',
  unknown: '●',
};

const ROLE_COLORS: Record<SessionRole | 'unknown', string> = {
  manager: 'text-purple-400',
  startup: 'text-blue-400',
  implementation: 'text-cyan-400',
  coordinator: 'text-orange-400',
  reviewer: 'text-green-400',
  supervisor: 'text-yellow-400',
  research: 'text-pink-400',
  planning: 'text-blue-300',
  unknown: 'text-gray-400',
};

// =============================================================================
// Helper Components
// =============================================================================

function ChevronSeparator(): JSX.Element {
  return (
    <svg
      class="w-3 h-3 text-muted flex-shrink-0"
      fill="none"
      stroke="currentColor"
      viewBox="0 0 24 24"
      aria-hidden="true"
    >
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
    </svg>
  );
}

/** Status indicator dot. */
function StatusDot(props: { status?: string }): JSX.Element {
  const colorClass = () => {
    switch (props.status) {
      case 'running':
        return 'bg-cyan-400 animate-pulse';
      case 'completed':
        return 'bg-green-400';
      case 'failed':
        return 'bg-red-400';
      case 'cancelled':
        return 'bg-gray-500';
      case 'queued':
      case 'provisioning':
        return 'bg-gray-400';
      case 'paused':
        return 'bg-yellow-400';
      default:
        return 'bg-gray-500';
    }
  };

  return (
    <span
      class={`inline-block w-1.5 h-1.5 rounded-full flex-shrink-0 ${colorClass()}`}
      title={props.status ?? 'unknown'}
    />
  );
}

/** Merge icon shown for sessions with multiple parents. */
function MergeIcon(props: { parentNames?: string[] }): JSX.Element {
  const tooltip = () =>
    props.parentNames ? `Merges: ${props.parentNames.join(' + ')}` : 'Merge node';

  return (
    <span class="inline-flex items-center text-[9px] text-yellow-400/70" title={tooltip()}>
      <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M7 8V6a2 2 0 012-2h6a2 2 0 012 2v2M7 8H5l7 8 7-8h-2M7 8h10"
        />
      </svg>
    </span>
  );
}

/** Compaction segment pills. */
function CompactionSegments(props: {
  segmentIds: string[];
  currentSessionId?: string;
  onNavigate: (id: string) => void;
}): JSX.Element {
  return (
    <Show when={props.segmentIds.length > 1}>
      <div class="flex items-center gap-0.5 ml-1">
        <For each={props.segmentIds}>
          {(segId, idx) => {
            const isCurrent = () => segId === props.currentSessionId;
            return (
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onNavigate(segId);
                }}
                class={`
                  w-4 h-1.5 rounded-sm transition-colors cursor-pointer
                  ${isCurrent() ? 'bg-cyan-400' : 'bg-gray-600 hover:bg-gray-500'}
                `}
                title={`Part ${idx() + 1} of ${props.segmentIds.length}`}
                aria-label={`Compaction segment ${idx() + 1} of ${props.segmentIds.length}`}
              />
            );
          }}
        </For>
      </div>
    </Show>
  );
}

/** A single session entry in the navigator dropdown. */
function SessionEntry(props: {
  session: CollapsedSession;
  currentSessionId?: string;
  onNavigate: (id: string) => void;
}): JSX.Element {
  const isCurrent = () => props.session.segmentIds.includes(props.currentSessionId ?? '');

  return (
    <button
      onClick={e => {
        e.stopPropagation();
        props.onNavigate(props.session.effectiveId);
      }}
      class={`
        w-full text-left px-3 py-1.5 text-[11px] font-mono
        flex items-center gap-2 transition-colors cursor-pointer
        ${isCurrent() ? 'bg-cyan-500/10 text-cyan-300' : 'text-secondary hover:bg-surface-hover/50 hover:text-heading'}
      `}
      data-testid={`session-entry-${props.session.originSession.id}`}
    >
      {/* Status dot */}
      <StatusDot {...(props.session.status ? { status: props.session.status } : {})} />

      {/* Name */}
      <span class="truncate min-w-0 flex-1">{props.session.name}</span>

      {/* Merge indicator */}
      <Show when={props.session.isMerge}>
        <MergeIcon
          {...(props.session.mergeParentNames
            ? { parentNames: props.session.mergeParentNames }
            : {})}
        />
      </Show>

      {/* Compaction segment pills */}
      <CompactionSegments
        segmentIds={props.session.segmentIds}
        {...(props.currentSessionId ? { currentSessionId: props.currentSessionId } : {})}
        onNavigate={props.onNavigate}
      />

      {/* Current indicator */}
      <Show when={isCurrent()}>
        <span class="text-cyan-400 text-[9px] flex-shrink-0">◄</span>
      </Show>
    </button>
  );
}

/** Role group section in the dropdown. */
function RoleGroup(props: {
  group: SessionGraphGroup;
  currentSessionId?: string;
  onNavigate: (id: string) => void;
}): JSX.Element {
  const role = () => props.group.role;
  const count = () => props.group.sessions.length;

  return (
    <div data-testid={`role-group-${role()}`}>
      {/* Group header */}
      <div class="px-3 py-1 flex items-center gap-1.5 border-b border-white/[0.06]">
        <span class={`text-[9px] ${ROLE_COLORS[role()]}`}>{ROLE_ICONS[role()]}</span>
        <span class="text-[9px] font-bold uppercase tracking-wider text-muted flex-1">
          {props.group.label}
        </span>
        <span class="text-[9px] text-muted">{count()}</span>
      </div>

      {/* Session entries */}
      <For each={props.group.sessions}>
        {session => (
          <SessionEntry
            session={session}
            {...(props.currentSessionId ? { currentSessionId: props.currentSessionId } : {})}
            onNavigate={props.onNavigate}
          />
        )}
      </For>
    </div>
  );
}

/** Legacy flat sibling dropdown (backward compat). */
function LegacySiblingsDropdown(props: {
  siblings: SiblingSession[];
  currentSessionId: string;
  onSelect: (sessionId: string) => void;
  isOpen: boolean;
  onClose: () => void;
}): JSX.Element {
  return (
    <Show when={props.isOpen}>
      <div class="fixed inset-0 z-40" onClick={() => props.onClose()} />
      <div
        class="absolute top-full left-0 mt-1 z-50 min-w-[200px] max-h-60 bg-surface-overlay border border-default rounded-lg shadow-lg shadow-black/50 overflow-y-auto"
        data-testid="siblings-dropdown"
      >
        <div class="py-1">
          <For each={props.siblings}>
            {sibling => (
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onSelect(sibling.id);
                  props.onClose();
                }}
                class={`w-full px-3 py-2 text-left text-sm transition-colors ${
                  sibling.id === props.currentSessionId
                    ? 'bg-cyan-500/10 text-cyan-400'
                    : 'text-primary hover:bg-surface-hover hover:text-heading'
                }`}
                data-testid={`sibling-${sibling.id}`}
              >
                <div class="flex items-center gap-2">
                  <div
                    class={`w-1.5 h-1.5 rounded-full ${
                      sibling.id === props.currentSessionId ? 'bg-cyan-400' : 'bg-gray-600'
                    }`}
                  />
                  <span class="truncate">{sibling.name}</span>
                </div>
              </button>
            )}
          </For>
        </div>
      </div>
    </Show>
  );
}

// =============================================================================
// Component
// =============================================================================

export function SessionBreadcrumbs(props: SessionBreadcrumbsProps): JSX.Element {
  const [isDropdownOpen, setIsDropdownOpen] = createSignal(false);

  const currentSession = () => {
    const active = props.sessionPath.find(s => s.isActive);
    return active ?? props.sessionPath[props.sessionPath.length - 1];
  };

  const hasGraphData = () => props.sessionGraph && props.sessionGraph.groups.length > 0;

  return (
    <nav
      class="flex items-center gap-1 text-sm"
      aria-label="Session navigation"
      data-testid="session-breadcrumbs"
    >
      {/* Workspace link */}
      <button
        onClick={e => {
          e.stopPropagation();
          props.onWorkspaceClick();
        }}
        class="flex items-center gap-1.5 px-2 py-1 rounded text-secondary hover:text-heading hover:bg-surface-hover transition-colors"
        title="Go to workspace"
        aria-label="Go to workspace"
        data-testid="workspace-link"
      >
        <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z"
          />
        </svg>
        <span class="truncate max-w-[120px] text-xs">{props.workspaceName}</span>
      </button>

      {/* Session path breadcrumbs (truncate middle for deep paths) */}
      <For
        each={(() => {
          const path = props.sessionPath;
          if (path.length <= 4) return path;
          return [
            path[0]!,
            { id: '__ellipsis__', name: '…' } as SessionPathEntry,
            ...path.slice(-2),
          ];
        })()}
      >
        {(session, index) => {
          const displayPath = (() => {
            const path = props.sessionPath;
            if (path.length <= 4) return path;
            return [
              path[0]!,
              { id: '__ellipsis__', name: '…' } as SessionPathEntry,
              ...path.slice(-2),
            ];
          })();
          const isLast = () => index() === displayPath.length - 1;
          const isEllipsis = () => session.id === '__ellipsis__';

          return (
            <>
              <ChevronSeparator />

              {/* Ellipsis placeholder */}
              <Show when={isEllipsis()}>
                <span class="px-1 text-xs text-muted">…</span>
              </Show>

              {/* Non-last, non-ellipsis: clickable parent breadcrumb */}
              <Show when={!isLast() && !isEllipsis()}>
                <button
                  onClick={e => {
                    e.stopPropagation();
                    props.onNavigate(session.id);
                  }}
                  class="px-1.5 py-1 rounded truncate max-w-[120px] text-xs text-secondary hover:text-heading hover:bg-surface-hover transition-colors"
                  title={session.name}
                  data-testid={`breadcrumb-${session.id}`}
                >
                  {session.name}
                </button>
              </Show>

              {/* Last item: current session with dropdown trigger */}
              <Show when={isLast() && !isEllipsis()}>
                <div class="relative">
                  <button
                    onClick={e => {
                      e.stopPropagation();
                      setIsDropdownOpen(!isDropdownOpen());
                    }}
                    class={`
                      flex items-center gap-1 px-1.5 py-1 rounded text-xs transition-colors
                      ${session.isActive ? 'text-cyan-300 font-medium' : 'text-secondary'}
                      hover:bg-surface-hover cursor-pointer
                    `}
                    title="Session navigator"
                    aria-expanded={isDropdownOpen()}
                    aria-haspopup="true"
                    data-testid={`breadcrumb-dropdown-${session.id}`}
                  >
                    <span class="truncate max-w-[150px]">{session.name}</span>

                    {/* Compaction segment indicator */}
                    <Show when={session.compactionSegment}>
                      <span class="text-[9px] text-muted font-normal">
                        ({session.compactionSegment})
                      </span>
                    </Show>

                    {/* Dropdown chevron */}
                    <svg
                      class={`w-3 h-3 transition-transform ${isDropdownOpen() ? 'rotate-180' : ''}`}
                      fill="none"
                      stroke="currentColor"
                      viewBox="0 0 24 24"
                    >
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M19 9l-7 7-7-7"
                      />
                    </svg>
                  </button>

                  {/* Session Navigator Dropdown (DAG) */}
                  <Show when={isDropdownOpen() && hasGraphData()}>
                    <div class="fixed inset-0 z-40" onClick={() => setIsDropdownOpen(false)} />
                    <div
                      class="absolute top-full right-0 mt-1 z-50 w-80 max-h-[420px] bg-surface-page border border-default rounded-lg shadow-lg shadow-black/50 overflow-hidden flex flex-col"
                      data-testid="session-navigator"
                    >
                      {/* Header */}
                      <div class="px-3 py-2 border-b border-white/[0.06] flex items-center justify-between flex-shrink-0">
                        <span class="text-[10px] font-bold uppercase tracking-wider text-muted">
                          Task Sessions
                        </span>
                        <span class="text-[10px] text-muted">{props.sessionGraph!.totalCount}</span>
                      </div>

                      {/* Scrollable content */}
                      <div class="overflow-y-auto flex-1">
                        <For each={props.sessionGraph!.groups}>
                          {group => (
                            <RoleGroup
                              group={group}
                              {...(props.currentSessionId
                                ? { currentSessionId: props.currentSessionId }
                                : {})}
                              onNavigate={id => {
                                props.onNavigate(id);
                                setIsDropdownOpen(false);
                              }}
                            />
                          )}
                        </For>
                      </div>
                    </div>
                  </Show>

                  {/* Legacy siblings dropdown (fallback) */}
                  <Show when={isDropdownOpen() && !hasGraphData() && props.siblings}>
                    <LegacySiblingsDropdown
                      siblings={props.siblings!}
                      currentSessionId={currentSession()?.id ?? ''}
                      onSelect={id => {
                        props.onNavigate(id);
                        setIsDropdownOpen(false);
                      }}
                      isOpen={true}
                      onClose={() => setIsDropdownOpen(false)}
                    />
                  </Show>
                </div>
              </Show>
            </>
          );
        }}
      </For>

      {/* Depth indicator */}
      <Show when={props.sessionPath.length > 1}>
        <div
          class="ml-1 px-1 py-0.5 rounded bg-surface-hover/50 text-[9px] text-muted"
          title="Session depth"
          aria-hidden="true"
          data-testid="depth-indicator"
        >
          L{props.sessionPath.length}
        </div>
      </Show>

      {/* Total sessions count badge */}
      <Show when={props.sessionGraph && props.sessionGraph.totalCount > 1}>
        <div
          class="ml-1 px-1.5 py-0.5 rounded bg-cyan-500/10 text-[9px] text-cyan-400 font-mono"
          title={`${props.sessionGraph!.totalCount} sessions in this task`}
          data-testid="session-count-badge"
        >
          {props.sessionGraph!.totalCount}
        </div>
      </Show>
    </nav>
  );
}

export default SessionBreadcrumbs;

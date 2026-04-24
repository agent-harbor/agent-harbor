/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionBreadcrumbs — breadcrumb bar + SessionGraph dropdown.
 *
 * The breadcrumb bar shows the canonical path to the current session.
 * Clicking the dropdown chevron opens the SessionGraph component
 * as a panel below the breadcrumbs, showing the full execution DAG.
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import type { SessionInfo, SessionGraphData } from '~/viewmodel/session-breadcrumbs-vm';
import { SessionGraph } from './SessionGraph';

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
  /** All sessions for the SessionGraph dropdown. */
  sessions?: SessionInfo[];
  /** Session graph stats for badges. */
  sessionGraph?: SessionGraphData;
  /** Currently active session ID. */
  currentSessionId?: string;
  onNavigate: (sessionId: string) => void;
  onWorkspaceClick: () => void;
}

// =============================================================================
// Helpers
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

// =============================================================================
// Component
// =============================================================================

export function SessionBreadcrumbs(props: SessionBreadcrumbsProps): JSX.Element {
  const [isDropdownOpen, setIsDropdownOpen] = createSignal(false);

  const hasSessions = () => props.sessions && props.sessions.length > 0;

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

              {/* Non-last: clickable parent breadcrumb */}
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

              {/* Last: current session with SessionGraph dropdown */}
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

                    <Show when={session.compactionSegment}>
                      <span class="text-[9px] text-muted font-normal">
                        ({session.compactionSegment})
                      </span>
                    </Show>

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

                  {/* SessionGraph dropdown panel */}
                  <Show when={isDropdownOpen() && hasSessions()}>
                    <div class="fixed inset-0 z-40" onClick={() => setIsDropdownOpen(false)} />
                    <div
                      class="absolute top-full right-0 mt-1 z-50 min-w-[360px] max-w-[700px] shadow-lg shadow-black/50"
                      data-testid="session-navigator"
                    >
                      <SessionGraph
                        sessions={props.sessions!}
                        currentSessionId={props.currentSessionId ?? ''}
                        onNavigate={id => {
                          props.onNavigate(id);
                          setIsDropdownOpen(false);
                        }}
                        onClose={() => setIsDropdownOpen(false)}
                      />
                    </div>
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

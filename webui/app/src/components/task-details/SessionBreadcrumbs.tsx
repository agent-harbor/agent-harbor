/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionBreadcrumbs — breadcrumb bar + SessionGraph dropdown + (optional)
 * live-agents row with a Manager-popup trigger.
 *
 * The breadcrumb bar shows the canonical path to the current session.
 * Clicking the dropdown chevron opens the SessionGraph component as a
 * panel below the breadcrumbs, showing the full execution DAG.
 *
 * When `activeAgents` is supplied, a pill is rendered at the tail of the
 * breadcrumb with one AgentAvatar per currently-live session in the task.
 * The Manager avatar is wrapped in a chevron group: clicking the chevron
 * fires `onToggleManagerPopup`, and the parent provides the popup body via
 * `renderManagerPopup` (typically a Manager-targeted InstructionsCard).
 */

import { createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';
import type { SessionInfo, SessionGraphData } from '~/viewmodel/session-breadcrumbs-vm';
import { SessionGraph } from './SessionGraph';
import { AgentAvatar } from './AgentAvatar';
import type { ActiveAgent } from './agent-roles';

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

  // ---------------------------------------------------------------------------
  // Live-agents row + Manager popup (optional)
  //
  // When `activeAgents` is provided, a chip row is appended to the
  // breadcrumb showing one AgentAvatar per live session. Clicking a leaf
  // avatar calls `onFocusAgent` (which the page wires to retarget the
  // bottom InstructionsCard). The Manager avatar is paired with a chevron
  // that opens a popup rendered by `renderManagerPopup`.
  // ---------------------------------------------------------------------------

  /** When present, renders the live-agents pill at the breadcrumb tail. */
  activeAgents?: readonly ActiveAgent[];
  /** Id of the agent currently targeted by the bottom InstructionsCard. */
  focusedAgentId?: string;
  /** Whether the Manager popup is open (controlled). */
  isManagerPopupOpen?: boolean;
  /** Click handler for a non-manager avatar. */
  onFocusAgent?: (id: string) => void;
  /** Click handler for the chevron next to the Manager avatar. */
  onToggleManagerPopup?: () => void;
  /** Called when the user dismisses the Manager popup (click-out, Esc, X). */
  onCloseManagerPopup?: () => void;
  /** Renders the body of the Manager popup (typically an InstructionsCard). */
  renderManagerPopup?: () => JSX.Element;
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

  // ---------------------------------------------------------------------------
  // Manager popup: outside-click + Escape to close, when controlled-open.
  // ---------------------------------------------------------------------------

  let managerPopupRef: HTMLDivElement | undefined;
  let managerChevronRef: HTMLDivElement | undefined;

  onMount(() => {
    if (typeof document === 'undefined') return;
    const onMouseDown = (e: MouseEvent) => {
      if (!props.isManagerPopupOpen) return;
      const target = e.target as Node;
      if (managerPopupRef?.contains(target)) return;
      if (managerChevronRef?.contains(target)) return;
      props.onCloseManagerPopup?.();
    };
    document.addEventListener('mousedown', onMouseDown);
    onCleanup(() => document.removeEventListener('mousedown', onMouseDown));
  });

  const managerAgent = () => props.activeAgents?.find(a => a.role === 'manager');
  const leafAgents = () => props.activeAgents?.filter(a => a.role !== 'manager') ?? [];

  return (
    <nav
      class="flex min-w-0 items-center gap-1 text-sm"
      aria-label="Session navigation"
      data-testid="session-breadcrumbs"
    >
      {/* Workspace link */}
      <button
        onClick={e => {
          e.stopPropagation();
          props.onWorkspaceClick();
        }}
        class="flex flex-shrink-0 items-center gap-1.5 px-2 py-1 rounded text-secondary hover:text-heading hover:bg-surface-hover transition-colors"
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
          class="ml-1 flex-shrink-0 px-1 py-0.5 rounded bg-surface-hover/50 text-[9px] text-muted"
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
          class="ml-1 flex-shrink-0 px-1.5 py-0.5 rounded bg-cyan-500/10 text-[9px] text-cyan-400 font-mono"
          title={`${props.sessionGraph!.totalCount} sessions in this task`}
          data-testid="session-count-badge"
        >
          {props.sessionGraph!.totalCount}
        </div>
      </Show>

      {/* Live-agents row + Manager chevron + popup (optional) */}
      <Show when={props.activeAgents && props.activeAgents.length > 0}>
        <div
          class="ml-1.5 flex flex-shrink-0 items-center gap-1.5 rounded-full border border-white/[0.06] bg-surface-page/60 px-1.5 py-0.5"
          data-testid="active-agents-row"
          aria-label={`${props.activeAgents!.length} active agents for this task`}
        >
          <span class="pl-0.5 text-[8px] uppercase tracking-wider text-muted/70">
            {props.activeAgents!.length} live
          </span>
          <For each={leafAgents()}>
            {agent => (
              <AgentAvatar
                agent={agent}
                size="sm"
                isSelected={agent.id === props.focusedAgentId}
                onClick={() => props.onFocusAgent?.(agent.id)}
              />
            )}
          </For>

          {/* Manager: avatar + chevron, opens popup */}
          <Show when={managerAgent()}>
            {mgr => (
              <div
                ref={el => {
                  managerChevronRef = el;
                }}
                class="relative flex-shrink-0"
                data-testid="manager-chevron-group"
              >
                <div
                  class={`flex items-center gap-0.5 rounded-full pl-0.5 pr-0.5 py-0.5 transition-colors ${
                    props.isManagerPopupOpen
                      ? 'bg-purple-400/15 border border-purple-400/50'
                      : 'bg-purple-400/[0.06] border border-purple-400/25 hover:bg-purple-400/10'
                  }`}
                >
                  <AgentAvatar
                    agent={mgr()}
                    size="sm"
                    isSelected={mgr().id === props.focusedAgentId}
                    onClick={() => props.onFocusAgent?.(mgr().id)}
                  />
                  <button
                    type="button"
                    onClick={e => {
                      e.stopPropagation();
                      props.onToggleManagerPopup?.();
                    }}
                    class="flex h-5 w-5 cursor-pointer items-center justify-center rounded-full text-purple-200/80 hover:text-purple-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-purple-400"
                    aria-label="Message Manager"
                    aria-expanded={props.isManagerPopupOpen ? 'true' : 'false'}
                    aria-haspopup="dialog"
                    title="Message Manager (Ctrl+M)"
                    data-testid="manager-chevron-button"
                  >
                    <svg
                      class={`h-3 w-3 transition-transform ${
                        props.isManagerPopupOpen ? 'rotate-180' : ''
                      }`}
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
                </div>

                <Show when={props.isManagerPopupOpen}>
                  <div
                    ref={el => {
                      managerPopupRef = el;
                    }}
                    class="absolute right-0 top-full z-40 mt-2 w-[640px] rounded-lg border border-purple-400/30 bg-surface-page shadow-lg shadow-black/40"
                    role="dialog"
                    aria-label="Message Manager"
                    data-testid="manager-popover"
                  >
                    {props.renderManagerPopup?.()}
                  </div>
                </Show>
              </div>
            )}
          </Show>
        </div>
      </Show>
    </nav>
  );
}

export default SessionBreadcrumbs;

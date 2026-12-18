/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionBreadcrumbs - breadcrumb bar, SessionGraph dropdown, and optional
 * live-agents row with a Manager-popup trigger.
 *
 * The breadcrumb bar shows the canonical path to the current session.
 * Clicking the current crumb (the title; it has no chevron) opens the SessionGraph component
 * as a panel below the breadcrumbs, showing the full execution DAG.
 */

import { Present } from '../common/Present';
import { createEffect, createSignal, For, onCleanup, onMount, Show, type JSX } from 'solid-js';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '../../lib/popup-position.js';
import type { SessionInfo, SessionGraphData } from '../../viewmodel/session-breadcrumbs-vm.js';
import { format, t, tn } from '../../l10n';
import { SessionGraph } from './SessionGraph.js';
import { AgentAvatar } from './AgentAvatar.js';
import { ManagerAskerPair, type ManagerAskerPairProps } from './ManagerAskerPair.js';
import { BAR_ICON_TONE_CLASS } from './bar-icon-button.js';
import { ROLE_LABEL, type ActiveAgent } from './agent-roles.js';

// =============================================================================
// Types
// =============================================================================

export interface SessionPathEntry {
  id: string;
  name: string;
  /** The name's tooltip, when it says more than the name (default: the name). */
  tooltip?: string;
  isActive?: boolean;
  compactionSegment?: string;
}

export interface SiblingSession {
  id: string;
  name: string;
}

export interface SessionBreadcrumbsProps {
  /**
   * The workspace crumb. Omit it (with `onWorkspaceClick`) where the page has
   * another way back to the dashboard: the task details page has the
   * hamburger menu, and shows only the task trail (TDP-AREQ2).
   */
  workspaceName?: string;
  sessionPath: SessionPathEntry[];
  /** All sessions for the SessionGraph dropdown. */
  sessions?: SessionInfo[];
  /** Session graph stats for badges. */
  sessionGraph?: SessionGraphData;
  /** Currently active session ID. */
  currentSessionId?: string;
  onNavigate: (sessionId: string) => void;
  onWorkspaceClick?: () => void;
  /** When present, renders the live-agents pill at the breadcrumb tail. */
  activeAgents?: readonly ActiveAgent[];
  /** Id of the agent currently targeted by the bottom InstructionsCard. */
  focusedAgentId?: string;
  /** Whether the Manager popup is open. */
  isManagerPopupOpen?: boolean;
  /** Click handler for a non-manager avatar. */
  onFocusAgent?: (id: string) => void;
  /** Click handler for the chevron next to the Manager avatar. */
  onToggleManagerPopup?: () => void;
  /** Called when the user dismisses the Manager popup. */
  onCloseManagerPopup?: () => void;
  /** Renders the body of the Manager popup. */
  renderManagerPopup?: () => JSX.Element;
  /**
   * What follows the current crumb, before the badges: the task page puts the
   * copy-branch and the milestone-progress buttons there (the April design,
   * `c09a6c019:webui/app/src/stories/Pages.stories.tsx`).
   */
  trailing?: JSX.Element;
  /**
   * Drawn in front of the current crumb's name: the task page puts the plan's
   * progress pie there (operator, 2026-11-18: "a pie indicator in front of the
   * task/initiative name in the breadcrumbs").
   */
  leading?: JSX.Element;
}

// =============================================================================
// Helpers
// =============================================================================

/**
 * The current crumb's dropdown: the task's session graph (the operator,
 * 2026-11-19, kept for now with a clearer name).
 */
export const sessionsOfThisTaskLabel = () => format(t`Sessions of this task`);

/** The current crumb's accessible name: the session's name, then what the button opens. */
function currentCrumbLabel(session: string): string {
  return format(
    t({ comment: 'session: the name of the session on screen' })`${session}: sessions of this task`,
  );
}

/** The workspace crumb's tooltip and accessible name. */
const goToWorkspaceLabel = () => format(t`Go to workspace`);

/** The Manager chevron's accessible name, and its popup's. */
const messageManagerLabel = () => format(t`Message Manager`);

/** An agent as the live-agents pill lists it: its role, then its own label. */
function roleAndAgent(role: string, agent: string): string {
  return format(
    t({
      comment:
        'role: the agent role, such as Reviewer; agent: the agent label, often the task prompt',
    })`${role}: ${agent}`,
  );
}

function ChevronSeparator(): JSX.Element {
  return (
    <svg
      data-testid="breadcrumb-separator"
      class="w-3 h-3 text-muted flex-shrink-0 rtl:-scale-x-100"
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

/** The session navigator's width (clamped to the viewport). */
const NAVIGATOR_WIDTH_PX = 520;

export function SessionBreadcrumbs(props: SessionBreadcrumbsProps): JSX.Element {
  const [isDropdownOpen, setIsDropdownOpen] = createSignal(false);
  // The navigator is placed on the viewport under its trigger (`fixed`), so the
  // nav's sideways clip, which truncates a long title, never cuts its rows.
  let trigger: HTMLButtonElement | undefined;
  const [navigatorAt, setNavigatorAt] = createSignal<AnchoredPopupPosition | null>(null);
  let navigator: HTMLDivElement | undefined;
  const toggleNavigator = () => setIsDropdownOpen(open => !open);
  // Placed by the shared popup helper and kept there while open; its edges
  // settle against the column and the rows under it (POP-54).
  createEffect(() => {
    if (!isDropdownOpen()) {
      setNavigatorAt(null);
      return;
    }
    const place = (height?: number) => {
      if (!trigger) return;
      setNavigatorAt(
        anchoredPopupPosition(trigger, NAVIGATOR_WIDTH_PX, {
          side: 'below',
          ...(height !== undefined ? { height } : {}),
        }),
      );
    };
    place();
    onCleanup(
      followAnchor(
        () => trigger,
        place,
        () => navigator,
      ),
    );
  });

  const hasSessions = () => props.sessions && props.sessions.length > 0;
  const hasWorkspace = () => props.workspaceName !== undefined;

  return (
    <nav
      class="flex min-w-0 max-w-full items-center gap-1 overflow-x-clip text-sm"
      aria-label={format(t`Session navigation`)}
      data-testid="session-breadcrumbs"
    >
      {/* Workspace link */}
      <Show when={hasWorkspace()}>
        <button
          onClick={e => {
            e.stopPropagation();
            props.onWorkspaceClick?.();
          }}
          class="hidden min-w-0 flex-none items-center gap-1.5 rounded px-2 py-1 text-secondary transition-colors hover:bg-surface-hover hover:text-heading sm:flex"
          title={goToWorkspaceLabel()}
          aria-label={goToWorkspaceLabel()}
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
          <span class="min-w-0 truncate text-xs sm:max-w-[120px]" dir="auto">
            {props.workspaceName}
          </span>
        </button>
      </Show>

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
              {/* The first segment follows the workspace crumb; without one nothing leads it. */}
              <Show when={hasWorkspace() || index() > 0}>
                <ChevronSeparator />
              </Show>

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
                  dir="auto"
                  data-testid={`breadcrumb-${session.id}`}
                >
                  {session.name}
                </button>
              </Show>

              {/* Last: current session with SessionGraph dropdown */}
              <Show when={isLast() && !isEllipsis()}>
                {/* The title takes up to 40rem (the operator, 2026-11-19: "increase the
                    maximum length of title in the breadcrumb significantly") and
                    shrinks, truncating, only when the bar has no room for it. On a
                    touch screen it shrinks no further than its 44 px target, so the
                    grown button does not spill over the next control
                    (WebUI-PRD.md WUI-PHONE-AREQ1). */}
                <div class="relative flex min-w-0 flex-1 items-center gap-0.5 sm:flex-initial pointer-coarse:min-w-[var(--touch-target)]">
                  {props.leading}
                  <button
                    ref={trigger}
                    onClick={e => {
                      e.stopPropagation();
                      toggleNavigator();
                    }}
                    class={`
                      flex min-w-0 max-w-full items-center gap-1 rounded px-1.5 py-1 transition-colors sm:max-w-[40rem]
                      ${
                        // The page's title: the one title-slot style of every shell
                        // page (PageTitleCrumbs: 14 px / 600 in the heading colour,
                        // TOP-63), not a brand link.
                        session.isActive
                          ? 'text-sm font-semibold text-heading'
                          : 'text-xs text-secondary'
                      }
                      hover:bg-surface-hover cursor-pointer aria-expanded:bg-brand/15
                      ${BAR_ICON_TONE_CLASS}
                    `}
                    title={sessionsOfThisTaskLabel()}
                    aria-label={currentCrumbLabel(session.name)}
                    aria-expanded={isDropdownOpen()}
                    aria-haspopup="true"
                    data-testid={`breadcrumb-dropdown-${session.id}`}
                  >
                    {/* The name's own tooltip is the whole name, when truncated. */}
                    <span
                      class="min-w-0 flex-1 truncate"
                      title={session.tooltip ?? session.name}
                      dir="auto"
                    >
                      {session.name}
                    </span>

                    <Show when={session.compactionSegment}>
                      <span class="text-[11px] text-muted font-normal">
                        ({session.compactionSegment})
                      </span>
                    </Show>

                    {/* No chevron after the title (the operator, 2026-11-19; TDP-AREQ18). */}
                  </button>

                  {/* SessionGraph dropdown panel */}
                  <Show when={isDropdownOpen() && hasSessions()}>
                    <div class="fixed inset-0 z-40" onClick={() => setIsDropdownOpen(false)} />
                    <div
                      ref={navigator}
                      class={`z-50 flex flex-col overflow-hidden popup-surface ${
                        navigatorAt() ? 'fixed' : 'absolute top-full start-0 mt-1 w-[360px]'
                      }`}
                      style={navigatorAt() ? anchoredPopupStyle(navigatorAt()!) : undefined}
                      data-testid="session-navigator"
                    >
                      <div class="popup-scroll max-h-[70vh] min-h-0 flex-1">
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
                    </div>
                  </Show>
                </div>
              </Show>
            </>
          );
        }}
      </For>

      {props.trailing}

      {/* Depth indicator */}
      <Show when={props.sessionPath.length > 1}>
        <div
          class="ms-1 flex-shrink-0 px-1 py-0.5 rounded bg-surface-hover/50 text-[11px] text-muted"
          title={format(t`Session depth`)}
          aria-hidden="true"
          data-testid="depth-indicator"
        >
          {depthLabel(props.sessionPath.length)}
        </div>
      </Show>

      {/* Total sessions count badge */}
      <Show when={props.sessionGraph && props.sessionGraph.totalCount > 1}>
        <div
          // Yields first below 1024 px, so the title keeps its room (TOP-37).
          class="ms-1 hidden flex-shrink-0 rounded bg-surface-hover px-1.5 py-0.5 font-mono text-[11px] text-secondary lg:block"
          title={sessionCountTitle(props.sessionGraph!.totalCount)}
          data-testid="session-count-badge"
        >
          {props.sessionGraph!.totalCount}
        </div>
      </Show>

      <Show when={props.activeAgents && props.activeAgents.length > 0}>
        <ActiveAgentsPill
          agents={props.activeAgents!}
          {...(props.focusedAgentId !== undefined ? { focusedAgentId: props.focusedAgentId } : {})}
          {...(props.isManagerPopupOpen !== undefined
            ? { isManagerPopupOpen: props.isManagerPopupOpen }
            : {})}
          {...(props.onFocusAgent ? { onFocusAgent: props.onFocusAgent } : {})}
          {...(props.onToggleManagerPopup
            ? { onToggleManagerPopup: props.onToggleManagerPopup }
            : {})}
          {...(props.onCloseManagerPopup ? { onCloseManagerPopup: props.onCloseManagerPopup } : {})}
          {...(props.renderManagerPopup ? { renderManagerPopup: props.renderManagerPopup } : {})}
        />
      </Show>
    </nav>
  );
}

/** The depth badge: the current session's level in the path (`L3`). */
function depthLabel(depth: number): string {
  return format(
    t({
      comment: 'depth: the session level in the task, a number; L abbreviates level',
    })`L${depth}`,
  );
}

/** The session count badge's tooltip. */
function sessionCountTitle(count: number): string {
  return format(tn('{$count} session in this task', '{$count} sessions in this task', { count }));
}

export interface ActiveAgentsPillProps {
  agents: readonly ActiveAgent[];
  /** Id of the agent currently targeted by the bottom InstructionsCard. */
  focusedAgentId?: string;
  /** Whether the Manager popup is open. */
  isManagerPopupOpen?: boolean;
  onFocusAgent?: (id: string) => void;
  onToggleManagerPopup?: () => void;
  onCloseManagerPopup?: () => void;
  renderManagerPopup?: () => JSX.Element;
  /**
   * The shown item is a Manager's reframed question (TDP-AREQ26): the
   * Manager's fork is drawn directly before the asking session's glyph, the
   * pair in the asker's place among the agents (first, when the asker is not
   * live), and the Manager's own avatar at the end is left out while the
   * pair shows it.
   */
  pair?: ManagerAskerPairProps | undefined;
}

/**
 * The live-agents pill's "+N": a neutral counter disc as tall as the avatars,
 * after the last one with room for its status dot, so the stack reads as
 * "avatars, then how many more" (the Manager follows in its own group).
 */
const MORE_AGENTS_CLASS =
  'ms-0.5 inline-flex h-5 min-w-5 flex-none items-center justify-center rounded-full border border-bdr-interactive bg-surface-hover px-1 font-sans text-[11px] font-semibold leading-none tabular-nums text-secondary';

/** How many agents' avatars the live-agents pill shows before a "+N". */
export const LIVE_AGENTS_SHOWN = 3;

/**
 * The live-agents pill: the task's running agents and the Manager's chevron
 * that opens its popup. The breadcrumbs draw it at their tail; the task page
 * draws it after its crumb icons (operator, 2026-11-18: "The active agents
 * icons can come after the copy/share/adjust priority buttons").
 *
 * As small as the crumb icons, 24 px tall (operator, 2026-11-18: "make their
 * graphic a bit simpler and make them a bit smaller"): one flat 16 px circle
 * per agent, overlapping slightly, past {@link LIVE_AGENTS_SHOWN} a "+N" that
 * shows the rest; liveness is a small dot with a slow pulse.
 */

export function ActiveAgentsPill(props: ActiveAgentsPillProps): JSX.Element {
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

  const managerAgent = () => props.agents.find(a => a.role === 'manager');
  const leafAgents = () => props.agents.filter(a => a.role !== 'manager');
  // A paired asker that is not live still has its place: first.
  const pairedAskerLive = () =>
    !!props.pair && leafAgents().some(a => a.id === props.pair!.asker.id);
  // Past LIVE_AGENTS_SHOWN avatars, a "+N" shows the rest on a click.
  const [showAll, setShowAll] = createSignal(false);
  const shownLeaves = () => {
    const leaves = leafAgents();
    if (showAll() || leaves.length <= LIVE_AGENTS_SHOWN) return leaves;
    // The focused agent stays visible among the first ones.
    const first = leaves.slice(0, LIVE_AGENTS_SHOWN);
    const focused = leaves.find(a => a.id === props.focusedAgentId);
    return focused && !first.includes(focused) ? [...first.slice(0, -1), focused] : first;
  };
  const hiddenLeaves = () => leafAgents().filter(a => !shownLeaves().includes(a));
  const showHiddenTitle = () => {
    const agents = hiddenLeaves()
      .map(a => roleAndAgent(ROLE_LABEL[a.role] ?? a.role, a.label))
      .join(', ');
    return format(
      t({
        comment: 'agents: the comma-separated agents the button shows, each as role: label',
      })`Show ${agents}`,
    );
  };
  const name = () => {
    const count = props.agents.length;
    // By role: an agent's own label (often the task's prompt) is its avatar's tooltip.
    const roles = props.agents.map(a => ROLE_LABEL[a.role] ?? a.role).join(', ');
    return format(
      tn(
        '{$count} live agent: {$roles}',
        '{$count} live agents: {$roles}',
        { count, roles },
        { comment: 'roles: the comma-separated roles of the agents, such as Manager, Reviewer' },
      ),
    );
  };

  return (
    <div
      class="ms-1 inline-flex h-6 flex-shrink-0 items-center gap-1 rounded-md px-1"
      role="group"
      data-testid="active-agents-row"
      aria-label={name()}
      title={name()}
    >
      <Show when={props.pair && !pairedAskerLive()}>
        <ManagerAskerPair {...props.pair!} />
      </Show>
      {/* Below 1024 px only the first avatar and a "+N" count stay, so the
          title keeps its room (TOP-37). */}
      <div class="flex items-center gap-0.5 max-lg:[&>*:nth-child(n+2)]:hidden">
        <For each={shownLeaves()}>
          {agent => (
            <Show
              when={props.pair?.asker.id === agent.id}
              fallback={
                <AgentAvatar
                  agent={agent}
                  size="xs"
                  isSelected={agent.id === props.focusedAgentId}
                  onClick={() => props.onFocusAgent?.(agent.id)}
                />
              }
            >
              <ManagerAskerPair {...props.pair!} />
            </Show>
          )}
        </For>
      </div>
      <Show when={leafAgents().length > 1}>
        <span
          class={`${MORE_AGENTS_CLASS} lg:hidden`}
          aria-hidden="true"
          data-testid="active-agents-more-narrow"
        >
          +{leafAgents().length - 1}
        </span>
      </Show>
      <Show when={hiddenLeaves().length > 0 || showAll()}>
        <button
          type="button"
          class={`${MORE_AGENTS_CLASS} max-lg:hidden hover:text-heading focus-ring `}
          aria-expanded={showAll()}
          title={showAll() ? format(t`Show fewer agents`) : showHiddenTitle()}
          data-testid="active-agents-more"
          onClick={() => setShowAll(v => !v)}
        >
          {showAll() ? '−' : `+${hiddenLeaves().length}`}
        </button>
      </Show>

      <Present when={managerAgent()}>
        {mgr => (
          <div
            ref={el => {
              managerChevronRef = el;
            }}
            class="relative ms-1 flex-shrink-0"
            data-testid="manager-chevron-group"
          >
            <div
              class={`flex h-5 items-center rounded-full ps-0.5 transition-colors ${
                props.isManagerPopupOpen ? 'bg-[var(--lane-7)]/15' : 'hover:bg-[var(--lane-7)]/10'
              }`}
            >
              <Show when={!props.pair}>
                <AgentAvatar
                  agent={mgr()}
                  size="xs"
                  isSelected={mgr().id === props.focusedAgentId}
                  onClick={() => props.onFocusAgent?.(mgr().id)}
                />
              </Show>
              <button
                type="button"
                onClick={e => {
                  e.stopPropagation();
                  props.onToggleManagerPopup?.();
                }}
                class="flex h-4 w-4 cursor-pointer items-center justify-center rounded-full text-[var(--lane-7)] hover:text-primary focus-ring"
                aria-label={messageManagerLabel()}
                aria-expanded={props.isManagerPopupOpen ? 'true' : 'false'}
                aria-haspopup="dialog"
                title={format(t`Message Manager (Ctrl+M)`)}
                data-testid="manager-chevron-button"
              >
                <svg
                  class={`h-2.5 w-2.5 transition-transform ${
                    props.isManagerPopupOpen ? 'rotate-180' : ''
                  }`}
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2.5"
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
                class="popup-surface absolute end-0 top-full z-50 mt-1 w-[640px] max-w-[calc(100vw-1rem)]"
                role="dialog"
                aria-label={messageManagerLabel()}
                data-testid="manager-popover"
              >
                {props.renderManagerPopup?.()}
              </div>
            </Show>
          </div>
        )}
      </Present>
    </div>
  );
}

export default SessionBreadcrumbs;

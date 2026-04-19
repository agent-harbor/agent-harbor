/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SessionBreadcrumbs -- Sub-session navigation breadcrumbs.
 *
 * This component provides navigation within a session hierarchy:
 * - Breadcrumb path: "workspace -> session-name" or "workspace -> parent -> child"
 * - Clickable workspace link (returns to task list)
 * - Dropdown for sibling sub-sessions
 * - Visual tree hierarchy indicator
 *
 * **M0.6 Implementation**: Session breadcrumbs for sub-session navigation.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Session path entry for breadcrumbs.
 */
export interface SessionPathEntry {
  /** Unique session identifier */
  id: string;
  /** Display name for the session */
  name: string;
  /** Whether this is the currently active session */
  isActive?: boolean;
}

/**
 * Sibling session entry for dropdown.
 */
export interface SiblingSession {
  /** Unique session identifier */
  id: string;
  /** Display name for the session */
  name: string;
}

/**
 * Props for the SessionBreadcrumbs component.
 */
export interface SessionBreadcrumbsProps {
  /** Name of the workspace */
  workspaceName: string;
  /** Path of sessions from root to current */
  sessionPath: SessionPathEntry[];
  /** Sibling sessions at the current level (for dropdown) */
  siblings?: SiblingSession[];
  /** Callback when a session is selected */
  onNavigate: (sessionId: string) => void;
  /** Callback when workspace is clicked */
  onWorkspaceClick: () => void;
}

// =============================================================================
// Helper Components
// =============================================================================

/**
 * Chevron separator between breadcrumb items.
 */
function ChevronSeparator(): JSX.Element {
  return (
    <svg
      class="w-4 h-4 text-muted flex-shrink-0"
      fill="none"
      stroke="currentColor"
      viewBox="0 0 24 24"
      aria-hidden="true"
    >
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
    </svg>
  );
}

/**
 * Dropdown menu for sibling sessions.
 */
function SiblingsDropdown(props: {
  siblings: SiblingSession[];
  currentSessionId: string;
  onSelect: (sessionId: string) => void;
  isOpen: boolean;
  onClose: () => void;
}): JSX.Element {
  return (
    <Show when={props.isOpen}>
      <div
        class={`
          absolute top-full left-0 mt-1 z-50
          min-w-[200px] max-h-60
          bg-surface-overlay border border-default rounded-lg
          shadow-lg shadow-black/50
          overflow-y-auto
        `}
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
                class={`
                  w-full px-3 py-2
                  text-left text-sm
                  transition-colors duration-200
                  ${
                    sibling.id === props.currentSessionId
                      ? 'bg-cyan-500/10 text-cyan-400'
                      : 'text-primary hover:bg-surface-hover hover:text-heading'
                  }
                `}
                data-testid={`sibling-${sibling.id}`}
              >
                <div class="flex items-center gap-2">
                  {/* Active indicator */}
                  <Show when={sibling.id === props.currentSessionId}>
                    <div class="w-1.5 h-1.5 rounded-full bg-cyan-400" aria-hidden="true" />
                  </Show>
                  <Show when={sibling.id !== props.currentSessionId}>
                    <div class="w-1.5 h-1.5 rounded-full bg-gray-600" aria-hidden="true" />
                  </Show>
                  <span class="truncate">{sibling.name}</span>
                </div>
              </button>
            )}
          </For>
        </div>

        {/* Empty state */}
        <Show when={props.siblings.length === 0}>
          <div class="px-3 py-2 text-sm text-muted">No other sessions</div>
        </Show>
      </div>
    </Show>
  );
}

// =============================================================================
// Component
// =============================================================================

/**
 * SessionBreadcrumbs component for session navigation.
 *
 * Features:
 * - Workspace link
 * - Session path breadcrumbs
 * - Sibling session dropdown
 * - Visual hierarchy indicators
 */
export function SessionBreadcrumbs(props: SessionBreadcrumbsProps): JSX.Element {
  const [isDropdownOpen, setIsDropdownOpen] = createSignal(false);

  // Get the current (active) session
  const currentSession = () => {
    const active = props.sessionPath.find(s => s.isActive);
    return active ?? props.sessionPath[props.sessionPath.length - 1];
  };

  // Handle click outside to close dropdown
  const handleClickOutside = () => {
    setIsDropdownOpen(false);
  };

  return (
    <nav
      class="flex items-center gap-1 text-sm"
      aria-label="Session navigation"
      data-testid="session-breadcrumbs"
      onClick={handleClickOutside}
    >
      {/* Workspace link */}
      <button
        onClick={e => {
          e.stopPropagation();
          props.onWorkspaceClick();
        }}
        class={`
          flex items-center gap-1.5
          px-2 py-1 rounded
          text-secondary
          hover:text-heading hover:bg-surface-hover
          transition-colors duration-200
        `}
        title="Go to workspace"
        aria-label="Go to workspace"
        data-testid="workspace-link"
      >
        {/* Folder icon */}
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z"
          />
        </svg>
        <span class="truncate max-w-[120px]">{props.workspaceName}</span>
      </button>

      {/* Session path */}
      <For each={props.sessionPath}>
        {(session, index) => {
          const isLast = () => index() === props.sessionPath.length - 1;
          const hasSiblings = () => isLast() && props.siblings && props.siblings.length > 1;

          return (
            <>
              {/* Separator */}
              <ChevronSeparator />

              {/* Session item */}
              <Show
                when={hasSiblings()}
                fallback={
                  <button
                    onClick={e => {
                      e.stopPropagation();
                      props.onNavigate(session.id);
                    }}
                    class={`
                      px-2 py-1 rounded
                      truncate max-w-[150px]
                      transition-colors duration-200
                      ${
                        session.isActive
                          ? 'text-brand-primary font-medium'
                          : 'text-secondary hover:text-heading hover:bg-surface-hover'
                      }
                    `}
                    title={session.name}
                    data-testid={`breadcrumb-${session.id}`}
                  >
                    {session.name}
                  </button>
                }
              >
                {/* Last item with dropdown */}
                <div class="relative">
                  <button
                    onClick={e => {
                      e.stopPropagation();
                      setIsDropdownOpen(!isDropdownOpen());
                    }}
                    class={`
                      flex items-center gap-1
                      px-2 py-1 rounded
                      transition-colors duration-200
                      ${session.isActive ? 'text-brand-primary font-medium' : 'text-secondary'}
                      hover:bg-surface-hover
                    `}
                    title="Select session"
                    aria-expanded={isDropdownOpen()}
                    aria-haspopup="true"
                    data-testid={`breadcrumb-dropdown-${session.id}`}
                  >
                    <span class="truncate max-w-[120px]">{session.name}</span>
                    {/* Dropdown chevron */}
                    <svg
                      class={`
                        w-3 h-3 transition-transform duration-200
                        ${isDropdownOpen() ? 'rotate-180' : ''}
                      `}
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

                  {/* Siblings dropdown */}
                  <SiblingsDropdown
                    siblings={props.siblings ?? []}
                    currentSessionId={currentSession()?.id ?? ''}
                    onSelect={props.onNavigate}
                    isOpen={isDropdownOpen()}
                    onClose={() => setIsDropdownOpen(false)}
                  />
                </div>
              </Show>
            </>
          );
        }}
      </For>

      {/* Tree branch indicator (visual decoration) */}
      <Show when={props.sessionPath.length > 1}>
        <div
          class="ml-2 px-1.5 py-0.5 rounded bg-surface-hover/50 text-[10px] text-muted"
          title="Session depth"
          aria-hidden="true"
          data-testid="depth-indicator"
        >
          L{props.sessionPath.length}
        </div>
      </Show>

      {/* Fork indicator if there are siblings */}
      <Show when={props.siblings && props.siblings.length > 1}>
        <div
          class="flex items-center gap-1 ml-1 px-1.5 py-0.5 rounded bg-yellow-500/10 text-[10px] text-yellow-400"
          title={`${props.siblings!.length} branches at this level`}
          data-testid="fork-count-indicator"
        >
          <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M8 7h12m0 0l-4-4m4 4l-4 4m0 6H4m0 0l4 4m-4-4l4-4"
            />
          </svg>
          <span>{props.siblings!.length}</span>
        </div>
      </Show>
    </nav>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default SessionBreadcrumbs;

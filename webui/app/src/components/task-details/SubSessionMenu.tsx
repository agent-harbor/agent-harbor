/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SubSessionMenu -- Popup menu for navigating between sibling sub-sessions.
 *
 * This component displays a popup menu with a tree-like visual hierarchy of
 * sub-sessions, enabling navigation between session branches created during
 * forking operations.
 *
 * **M18 Implementation**: Session Management and Sub-sessions.
 *
 * **Features**:
 * - Tree-like visual hierarchy with indentation and connecting lines
 * - Auto-generated names from branching prompt (first ~40 chars)
 * - Click to switch to sibling session
 * - Close on click outside
 * - Current session highlighting with cyan accent
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, createEffect, onMount, onCleanup, For, Show, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Information about a sub-session in the tree.
 */
export interface SubSessionInfo {
  /** Unique session identifier */
  id: string;
  /** Display name (auto-generated from branching prompt) */
  name: string;
  /** Depth level in the tree (0 = root) */
  depth: number;
  /** Parent session ID (null for root) */
  parentId: string | null;
  /** Whether this session has children */
  hasChildren: boolean;
  /** Timestamp of when the session was created */
  createdAt?: string;
}

/**
 * Props for the SubSessionMenu component.
 */
export interface SubSessionMenuProps {
  /** List of all sub-sessions in the tree */
  sessions: SubSessionInfo[];
  /** Currently active session ID */
  currentSessionId: string;
  /** Position for the menu (screen coordinates) */
  position: { x: number; y: number };
  /** Whether the menu is open */
  isOpen: boolean;
  /** Callback when a session is selected */
  onSelect: (sessionId: string) => void;
  /** Callback when the menu should close */
  onClose: () => void;
}

// =============================================================================
// Constants
// =============================================================================

/** Maximum characters to show in session name before truncating */
const MAX_NAME_LENGTH = 40;

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Truncates a session name to the maximum length, adding ellipsis if needed.
 *
 * @param name - The full session name
 * @returns The possibly-truncated name
 */
export function truncateSessionName(name: string): string {
  if (name.length <= MAX_NAME_LENGTH) {
    return name;
  }
  return `${name.slice(0, MAX_NAME_LENGTH)}...`;
}

/**
 * Generates tree connector characters for visual hierarchy.
 *
 * @param depth - Current depth level
 * @param isLast - Whether this is the last item at this level
 * @returns String of tree connector characters
 */
export function getTreeConnector(depth: number, isLast: boolean): string {
  if (depth === 0) return '';
  const prefix = '  '.repeat(depth - 1);
  return prefix + (isLast ? '└─' : '├─');
}

/**
 * Sorts sessions into tree order for display (depth-first).
 *
 * @param sessions - Unsorted session list
 * @returns Sessions sorted for tree display
 */
export function sortSessionsForTree(sessions: SubSessionInfo[]): SubSessionInfo[] {
  // Build a map of parent -> children
  const childrenMap = new Map<string | null, SubSessionInfo[]>();

  for (const session of sessions) {
    const parentId = session.parentId;
    if (!childrenMap.has(parentId)) {
      childrenMap.set(parentId, []);
    }
    childrenMap.get(parentId)!.push(session);
  }

  // Sort children by creation time if available, otherwise by name
  for (const children of childrenMap.values()) {
    children.sort((a, b) => {
      if (a.createdAt && b.createdAt) {
        return a.createdAt.localeCompare(b.createdAt);
      }
      return a.name.localeCompare(b.name);
    });
  }

  // Depth-first traversal to build sorted list
  const result: SubSessionInfo[] = [];

  function traverse(parentId: string | null): void {
    const children = childrenMap.get(parentId) ?? [];
    for (const child of children) {
      result.push(child);
      traverse(child.id);
    }
  }

  traverse(null);
  return result;
}

/**
 * Determines if a session is the last sibling at its level.
 *
 * @param session - The session to check
 * @param allSessions - All sessions in the tree
 * @returns True if this is the last sibling
 */
export function isLastSibling(session: SubSessionInfo, allSessions: SubSessionInfo[]): boolean {
  const siblings = allSessions.filter(s => s.parentId === session.parentId);
  const lastSibling = siblings[siblings.length - 1];
  return lastSibling?.id === session.id;
}

// =============================================================================
// Component
// =============================================================================

/**
 * SubSessionMenu component for navigating between sub-sessions.
 *
 * Features:
 * - Tree-like visual hierarchy
 * - Auto-generated names from branching prompt
 * - Click to switch to sibling session
 * - Close on click outside
 * - Keyboard navigation support
 */
export function SubSessionMenu(props: SubSessionMenuProps): JSX.Element {
  let menuRef: HTMLDivElement | undefined;
  const [focusedIndex, setFocusedIndex] = createSignal(0);

  // Sort sessions for tree display
  const sortedSessions = () => sortSessionsForTree(props.sessions);

  // Handle click outside to close menu
  const handleClickOutside = (event: MouseEvent) => {
    if (menuRef && !menuRef.contains(event.target as Node)) {
      props.onClose();
    }
  };

  // Handle keyboard navigation
  const handleKeyDown = (event: KeyboardEvent) => {
    if (!props.isOpen) return;

    const sessions = sortedSessions();

    switch (event.key) {
      case 'ArrowDown':
        event.preventDefault();
        setFocusedIndex(prev => Math.min(prev + 1, sessions.length - 1));
        break;
      case 'ArrowUp':
        event.preventDefault();
        setFocusedIndex(prev => Math.max(prev - 1, 0));
        break;
      case 'Enter': {
        event.preventDefault();
        const focused = sessions[focusedIndex()];
        if (focused) {
          props.onSelect(focused.id);
        }
        break;
      }
      case 'Escape':
        event.preventDefault();
        props.onClose();
        break;
    }
  };

  // Set up event listeners
  onMount(() => {
    document.addEventListener('mousedown', handleClickOutside);
    document.addEventListener('keydown', handleKeyDown);
  });

  onCleanup(() => {
    document.removeEventListener('mousedown', handleClickOutside);
    document.removeEventListener('keydown', handleKeyDown);
  });

  // Reset focused index when menu opens
  createEffect(() => {
    if (props.isOpen) {
      // Focus on current session when opening
      const sessions = sortedSessions();
      const currentIndex = sessions.findIndex(s => s.id === props.currentSessionId);
      setFocusedIndex(currentIndex >= 0 ? currentIndex : 0);
    }
  });

  return (
    <Show when={props.isOpen}>
      <div
        ref={menuRef}
        class={`
          fixed z-50
          min-w-[280px] max-w-[400px] max-h-[400px]
          bg-surface-overlay border border-default rounded-lg
          shadow-lg shadow-black/50
          overflow-y-auto overflow-x-hidden
          backdrop-blur-sm
        `}
        style={{
          left: `${props.position.x}px`,
          top: `${props.position.y}px`,
        }}
        role="menu"
        aria-label="Sub-session navigation menu"
        data-testid="sub-session-menu"
      >
        {/* Header */}
        <div class="px-3 py-2 border-b border-default">
          <h3 class="text-xs font-medium text-secondary uppercase tracking-wider">
            Session Branches
          </h3>
        </div>

        {/* Session list */}
        <div class="py-1">
          <For each={sortedSessions()}>
            {(session, index) => {
              const isCurrent = () => session.id === props.currentSessionId;
              const isFocused = () => index() === focusedIndex();
              const isLast = () => isLastSibling(session, sortedSessions());

              return (
                <button
                  onClick={() => props.onSelect(session.id)}
                  onMouseEnter={() => setFocusedIndex(index())}
                  class={`
                    w-full px-3 py-2
                    text-left text-sm
                    transition-colors duration-200
                    flex items-center gap-2
                    ${
                      isCurrent()
                        ? 'bg-cyan-500/10 text-cyan-400'
                        : isFocused()
                          ? 'bg-surface-hover text-heading'
                          : 'text-primary hover:bg-surface-hover hover:text-heading'
                    }
                  `}
                  role="menuitem"
                  aria-current={isCurrent() ? 'true' : undefined}
                  data-testid={`sub-session-item-${session.id}`}
                >
                  {/* Tree connector */}
                  <span
                    class="font-mono text-muted flex-shrink-0 whitespace-pre"
                    aria-hidden="true"
                  >
                    {getTreeConnector(session.depth, isLast())}
                  </span>

                  {/* Branch indicator icon */}
                  <span class="flex-shrink-0" aria-hidden="true">
                    <Show
                      when={session.hasChildren}
                      fallback={
                        <svg
                          class="w-3.5 h-3.5 text-muted"
                          fill="none"
                          stroke="currentColor"
                          viewBox="0 0 24 24"
                        >
                          <circle cx="12" cy="12" r="3" stroke-width="2" />
                        </svg>
                      }
                    >
                      <svg
                        class="w-3.5 h-3.5 text-yellow-400"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M8 7h12m0 0l-4-4m4 4l-4 4m0 6H4m0 0l4 4m-4-4l4-4"
                        />
                      </svg>
                    </Show>
                  </span>

                  {/* Session name */}
                  <span class="truncate flex-1" title={session.name}>
                    {truncateSessionName(session.name)}
                  </span>

                  {/* Current indicator */}
                  <Show when={isCurrent()}>
                    <span class="flex-shrink-0">
                      <div class="w-2 h-2 rounded-full bg-cyan-400" aria-hidden="true" />
                    </span>
                  </Show>
                </button>
              );
            }}
          </For>
        </div>

        {/* Empty state */}
        <Show when={props.sessions.length === 0}>
          <div class="px-3 py-4 text-sm text-muted text-center">No sub-sessions created yet</div>
        </Show>

        {/* Footer hint */}
        <div class="px-3 py-2 border-t border-default">
          <p class="text-[10px] text-muted">
            <kbd class="px-1 py-0.5 bg-surface-hover rounded text-secondary">↑↓</kbd>
            {' Navigate '}
            <kbd class="px-1 py-0.5 bg-surface-hover rounded text-secondary">Enter</kbd>
            {' Select '}
            <kbd class="px-1 py-0.5 bg-surface-hover rounded text-secondary">Esc</kbd>
            {' Close'}
          </p>
        </div>
      </div>
    </Show>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default SubSessionMenu;

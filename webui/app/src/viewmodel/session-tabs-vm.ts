/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-10: Session Tabs ViewModel
 *
 * Manages session list navigation for multi-session tasks. Provides state for
 * the session tabs/pills that allow switching between sessions within a task.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. The View layer handles actual
 * rendering, animations, icons, and visual effects.
 *
 * **Key Behaviors** (from spec Section 3.3):
 * - Visual indicators for sessions under a task:
 *   - Completed (checkmark): Green checkmark
 *   - Active (play): Blue animated indicator
 *   - Failed (X): Red X
 *   - Queued (circle): Gray outline
 * - Clicking a session tab switches the activity timeline to that session's history
 * - Sessions are displayed as pills/tabs for quick navigation
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Usage**:
 * ```typescript
 * const sessionTabs = new SessionTabsVM({
 *   taskId: 'task-1',
 *   sessions: [
 *     { id: 'session-1', index: 1, status: 'completed', label: 'Planning' },
 *     { id: 'session-2', index: 2, status: 'active', label: 'Implementation' },
 *     { id: 'session-3', index: 3, status: 'queued', label: 'Review' },
 *   ],
 *   selectedSessionId: 'session-2',
 *   onSessionSelect: (sessionId) => loadSessionTimeline(sessionId),
 * });
 *
 * // Select a different session
 * sessionTabs.selectSession('session-1');
 *
 * // Add a new session
 * sessionTabs.addSession({ id: 'session-4', label: 'Fixes' });
 *
 * // Update session state
 * sessionTabs.updateSessionState('session-2', 'completed');
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Session status representing the current state of a session.
 *
 * Semantic enum - View layer maps to icons and styling:
 * - completed: Session finished successfully (green checkmark)
 * - active: Session is currently running (blue animated indicator)
 * - failed: Session terminated with error (red X)
 * - queued: Session is waiting to start (gray outline)
 */
export type SessionTabStatus = 'completed' | 'active' | 'failed' | 'queued';

/**
 * Represents a single session tab in the UI.
 */
export interface SessionTab {
  /** Unique session identifier */
  id: string;
  /** 1-based index of the session within the task */
  index: number;
  /** Current status of the session */
  status: SessionTabStatus;
  /** Display label (e.g., "Session 1", "Planning", "Review") */
  label: string;
  /** Parent session ID for sub-sessions (null for root sessions) */
  parentId?: string | null;
  /** Depth level in the session tree (0 = root) */
  depth?: number;
  /** Original branching prompt that created this sub-session */
  branchingPrompt?: string;
  /** Fork point index in the parent session's timeline where this branch was created */
  forkPoint?: number;
  /** Timestamp when the session was created */
  createdAt?: string;
}

/**
 * Configuration for adding a new session.
 */
export interface AddSessionConfig {
  /** Unique session identifier (required) */
  id: string;
  /** Display label (optional, defaults to "Session N") */
  label?: string;
  /** Initial status (optional, defaults to 'queued') */
  status?: SessionTabStatus;
  /** Index position (optional, defaults to next available) */
  index?: number;
  /** Parent session ID for sub-sessions (optional) */
  parentId?: string | null;
  /** Depth level in the session tree (optional, auto-calculated if parentId provided) */
  depth?: number;
  /** Original branching prompt for auto-generated labels (optional) */
  branchingPrompt?: string;
  /** Fork point index in the parent session's timeline (optional) */
  forkPoint?: number;
}

/**
 * Configuration for creating a sub-session.
 */
export interface CreateSubSessionConfig {
  /** Parent session ID to branch from */
  parentId: string;
  /** Fork point index in the parent session's timeline */
  forkPoint: number;
  /** The branching prompt/instructions */
  instructions: string;
  /** Optional custom session ID (auto-generated if not provided) */
  sessionId?: string;
  /** Optional custom label (auto-generated from instructions if not provided) */
  label?: string;
}

/**
 * Configuration for the SessionTabsVM.
 */
export interface SessionTabsConfig {
  /** Task identifier that owns these sessions */
  taskId: string;
  /** Initial list of sessions */
  sessions?: SessionTab[];
  /** Initially selected session ID */
  selectedSessionId?: string;
  /** Callback when a session is selected */
  onSessionSelect?: (sessionId: string) => void;
  /** Callback when a session state changes */
  onSessionStateChange?: (sessionId: string, newState: SessionTabStatus) => void;
  /** Callback when a session is added */
  onSessionAdded?: (session: SessionTab) => void;
  /** Callback when a session is removed */
  onSessionRemoved?: (sessionId: string) => void;
  /** Callback when a sub-session is created */
  onSubSessionCreated?: (session: SessionTab, parentId: string) => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * All valid session statuses.
 */
export const ALL_SESSION_STATUSES: readonly SessionTabStatus[] = [
  'completed',
  'active',
  'failed',
  'queued',
] as const;

/**
 * Checks if a status represents a terminal state (session finished).
 *
 * Terminal states: completed, failed
 *
 * @param status - Session status to check
 * @returns True if the session is in a terminal state
 */
export function isTerminalSessionStatus(status: SessionTabStatus): boolean {
  return status === 'completed' || status === 'failed';
}

/**
 * Checks if a status represents an active state (session in progress).
 *
 * @param status - Session status to check
 * @returns True if the session is active
 */
export function isActiveSessionStatus(status: SessionTabStatus): boolean {
  return status === 'active';
}

/**
 * Checks if a status represents a pending state (not yet started or finished).
 *
 * Pending states: queued
 *
 * @param status - Session status to check
 * @returns True if the session is pending
 */
export function isPendingSessionStatus(status: SessionTabStatus): boolean {
  return status === 'queued';
}

/**
 * Generates a default label for a session based on its index.
 *
 * @param index - 1-based session index
 * @returns Default label (e.g., "Session 1")
 */
export function generateDefaultSessionLabel(index: number): string {
  return `Session ${index}`;
}

/**
 * Validates a session tab's fields.
 *
 * @param session - Session tab to validate
 * @returns Array of validation error messages (empty if valid)
 */
export function validateSessionTab(session: SessionTab): string[] {
  const errors: string[] = [];

  if (!session.id || session.id.trim() === '') {
    errors.push('Session ID is required');
  }

  if (session.index < 1 || !Number.isInteger(session.index)) {
    errors.push('Session index must be a positive integer');
  }

  if (!ALL_SESSION_STATUSES.includes(session.status)) {
    errors.push(`Invalid session status: ${session.status}`);
  }

  if (!session.label || session.label.trim() === '') {
    errors.push('Session label is required');
  }

  return errors;
}

/**
 * Creates a deep copy of a session tab.
 *
 * @param session - Session tab to copy
 * @returns A new SessionTab with the same values
 */
export function cloneSessionTab(session: SessionTab): SessionTab {
  const cloned: SessionTab = {
    id: session.id,
    index: session.index,
    status: session.status,
    label: session.label,
  };

  // Only add optional properties if they are defined
  if (session.parentId !== undefined) {
    cloned.parentId = session.parentId;
  }
  if (session.depth !== undefined) {
    cloned.depth = session.depth;
  }
  if (session.branchingPrompt !== undefined) {
    cloned.branchingPrompt = session.branchingPrompt;
  }
  if (session.forkPoint !== undefined) {
    cloned.forkPoint = session.forkPoint;
  }
  if (session.createdAt !== undefined) {
    cloned.createdAt = session.createdAt;
  }

  return cloned;
}

/**
 * Compares two sessions by index for sorting.
 *
 * @param a - First session
 * @param b - Second session
 * @returns Negative if a < b, positive if a > b, zero if equal
 */
export function compareSessionsByIndex(a: SessionTab, b: SessionTab): number {
  return a.index - b.index;
}

/**
 * Finds the next available index for a new session.
 *
 * @param sessions - Current list of sessions
 * @returns The next available 1-based index
 */
export function getNextSessionIndex(sessions: readonly SessionTab[]): number {
  if (sessions.length === 0) {
    return 1;
  }
  const maxIndex = Math.max(...sessions.map(s => s.index));
  return maxIndex + 1;
}

/**
 * Counts sessions by status.
 *
 * @param sessions - List of sessions
 * @returns Map of status to count
 */
export function countSessionsByStatus(
  sessions: readonly SessionTab[],
): Map<SessionTabStatus, number> {
  const counts = new Map<SessionTabStatus, number>();

  for (const status of ALL_SESSION_STATUSES) {
    counts.set(status, 0);
  }

  for (const session of sessions) {
    const current = counts.get(session.status) ?? 0;
    counts.set(session.status, current + 1);
  }

  return counts;
}

/**
 * Finds the first session with a given status.
 *
 * @param sessions - List of sessions
 * @param status - Status to find
 * @returns The first matching session, or undefined
 */
export function findFirstSessionWithStatus(
  sessions: readonly SessionTab[],
  status: SessionTabStatus,
): SessionTab | undefined {
  return sessions.find(s => s.status === status);
}

/**
 * Finds the currently active session.
 *
 * @param sessions - List of sessions
 * @returns The active session, or undefined if none
 */
export function findActiveSession(sessions: readonly SessionTab[]): SessionTab | undefined {
  return findFirstSessionWithStatus(sessions, 'active');
}

/**
 * Checks if a session ID exists in the list.
 *
 * @param sessions - List of sessions
 * @param sessionId - Session ID to check
 * @returns True if the session exists
 */
export function sessionExists(sessions: readonly SessionTab[], sessionId: string): boolean {
  return sessions.some(s => s.id === sessionId);
}

/**
 * Finds a session by ID.
 *
 * @param sessions - List of sessions
 * @param sessionId - Session ID to find
 * @returns The session, or undefined if not found
 */
export function findSessionById(
  sessions: readonly SessionTab[],
  sessionId: string,
): SessionTab | undefined {
  return sessions.find(s => s.id === sessionId);
}

/**
 * Finds a session by index.
 *
 * @param sessions - List of sessions
 * @param index - 1-based index to find
 * @returns The session, or undefined if not found
 */
export function findSessionByIndex(
  sessions: readonly SessionTab[],
  index: number,
): SessionTab | undefined {
  return sessions.find(s => s.index === index);
}

/**
 * Gets the previous session in index order.
 *
 * @param sessions - List of sessions (assumed sorted)
 * @param currentId - Current session ID
 * @returns The previous session, or undefined if at start
 */
export function getPreviousSession(
  sessions: readonly SessionTab[],
  currentId: string,
): SessionTab | undefined {
  const sorted = [...sessions].sort(compareSessionsByIndex);
  const currentIndex = sorted.findIndex(s => s.id === currentId);

  if (currentIndex <= 0) {
    return undefined;
  }

  return sorted[currentIndex - 1];
}

/**
 * Gets the next session in index order.
 *
 * @param sessions - List of sessions (assumed sorted)
 * @param currentId - Current session ID
 * @returns The next session, or undefined if at end
 */
export function getNextSession(
  sessions: readonly SessionTab[],
  currentId: string,
): SessionTab | undefined {
  const sorted = [...sessions].sort(compareSessionsByIndex);
  const currentIndex = sorted.findIndex(s => s.id === currentId);

  if (currentIndex < 0 || currentIndex >= sorted.length - 1) {
    return undefined;
  }

  return sorted[currentIndex + 1];
}

// =============================================================================
// Sub-Session Helper Functions
// =============================================================================

/** Maximum length for auto-generated session names from branching prompts */
export const MAX_SUB_SESSION_NAME_LENGTH = 40;

/**
 * Generates a session name from a branching prompt.
 *
 * Takes the first ~40 characters of the prompt, trimmed and cleaned.
 *
 * @param prompt - The original branching prompt
 * @returns A cleaned, truncated session name
 */
export function generateSessionNameFromPrompt(prompt: string): string {
  if (!prompt) {
    return 'Untitled';
  }

  // Clean up whitespace and newlines
  const cleaned = prompt.replace(/\s+/g, ' ').trim();

  if (cleaned.length <= MAX_SUB_SESSION_NAME_LENGTH) {
    return cleaned;
  }

  // Truncate at word boundary if possible
  const truncated = cleaned.slice(0, MAX_SUB_SESSION_NAME_LENGTH);
  const lastSpace = truncated.lastIndexOf(' ');

  if (lastSpace > MAX_SUB_SESSION_NAME_LENGTH * 0.6) {
    return truncated.slice(0, lastSpace) + '...';
  }

  return truncated + '...';
}

/**
 * Generates a unique session ID for a sub-session.
 *
 * @param parentId - The parent session ID
 * @param timestamp - Optional timestamp (defaults to Date.now())
 * @returns A unique session ID
 */
export function generateSubSessionId(parentId: string, timestamp?: number): string {
  const ts = timestamp ?? Date.now();
  const random = Math.random().toString(36).substring(2, 8);
  return `${parentId}-sub-${ts}-${random}`;
}

/**
 * Gets the parent session of a given session.
 *
 * @param sessions - List of sessions
 * @param sessionId - Session ID to find parent for
 * @returns The parent session, or undefined if root or not found
 */
export function getParentSession(
  sessions: readonly SessionTab[],
  sessionId: string,
): SessionTab | undefined {
  const session = sessions.find(s => s.id === sessionId);
  if (!session || !session.parentId) {
    return undefined;
  }
  return sessions.find(s => s.id === session.parentId);
}

/**
 * Gets all child sessions of a given session.
 *
 * @param sessions - List of sessions
 * @param parentId - Parent session ID
 * @returns Array of child sessions
 */
export function getChildSessions(
  sessions: readonly SessionTab[],
  parentId: string,
): SessionTab[] {
  return sessions
    .filter(s => s.parentId === parentId)
    .sort((a, b) => {
      // Sort by creation time if available, otherwise by index
      if (a.createdAt && b.createdAt) {
        return a.createdAt.localeCompare(b.createdAt);
      }
      return a.index - b.index;
    });
}

/**
 * Gets sibling sessions (sessions with the same parent).
 *
 * @param sessions - List of sessions
 * @param sessionId - Session ID to find siblings for
 * @returns Array of sibling sessions (including the session itself)
 */
export function getSiblingSessions(
  sessions: readonly SessionTab[],
  sessionId: string,
): SessionTab[] {
  const session = sessions.find(s => s.id === sessionId);
  if (!session) {
    return [];
  }

  const parentId = session.parentId ?? null;
  return sessions
    .filter(s => (s.parentId ?? null) === parentId)
    .sort((a, b) => {
      if (a.createdAt && b.createdAt) {
        return a.createdAt.localeCompare(b.createdAt);
      }
      return a.index - b.index;
    });
}

/**
 * Builds the path from root to a given session (breadcrumb path).
 *
 * @param sessions - List of sessions
 * @param sessionId - Target session ID
 * @returns Array of sessions from root to target
 */
export function buildSessionPath(
  sessions: readonly SessionTab[],
  sessionId: string,
): SessionTab[] {
  const path: SessionTab[] = [];
  let currentId: string | null | undefined = sessionId;

  while (currentId) {
    const session = sessions.find(s => s.id === currentId);
    if (!session) {
      break;
    }
    path.unshift(session);
    currentId = session.parentId;
  }

  return path;
}

/**
 * Calculates the depth of a session in the hierarchy.
 *
 * @param sessions - List of sessions
 * @param sessionId - Session ID to calculate depth for
 * @returns The depth level (0 for root)
 */
export function calculateSessionDepth(
  sessions: readonly SessionTab[],
  sessionId: string,
): number {
  return buildSessionPath(sessions, sessionId).length - 1;
}

/**
 * Checks if a session is a root session (no parent).
 *
 * @param session - Session to check
 * @returns True if the session is a root session
 */
export function isRootSession(session: SessionTab): boolean {
  return !session.parentId;
}

/**
 * Checks if a session has any children.
 *
 * @param sessions - List of sessions
 * @param sessionId - Session ID to check
 * @returns True if the session has children
 */
export function hasChildrenSessions(
  sessions: readonly SessionTab[],
  sessionId: string,
): boolean {
  return sessions.some(s => s.parentId === sessionId);
}

/**
 * Gets all descendant sessions (children, grandchildren, etc.).
 *
 * @param sessions - List of sessions
 * @param sessionId - Root session ID
 * @returns Array of all descendant sessions
 */
export function getDescendantSessions(
  sessions: readonly SessionTab[],
  sessionId: string,
): SessionTab[] {
  const descendants: SessionTab[] = [];
  const queue = [sessionId];

  while (queue.length > 0) {
    const currentId = queue.shift()!;
    const children = getChildSessions(sessions, currentId);

    for (const child of children) {
      descendants.push(child);
      queue.push(child.id);
    }
  }

  return descendants;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Session Tabs component.
 *
 * Manages state for session tabs:
 * - Session list (ordered by index)
 * - Selected session tracking
 * - Session state management
 * - Navigation between sessions
 * - Adding/removing sessions
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (icons, colors, styling).
 */
export class SessionTabsVM {
  private _taskId: string;
  private _sessions: SessionTab[];
  private _selectedSessionId: string | null;

  private _onSessionSelect: ((sessionId: string) => void) | undefined;
  private _onSessionStateChange:
    | ((sessionId: string, newState: SessionTabStatus) => void)
    | undefined;
  private _onSessionAdded: ((session: SessionTab) => void) | undefined;
  private _onSessionRemoved: ((sessionId: string) => void) | undefined;
  private _onSubSessionCreated: ((session: SessionTab, parentId: string) => void) | undefined;

  /**
   * Creates a new SessionTabsVM instance.
   *
   * @param config - Configuration for the session tabs
   */
  constructor(config: SessionTabsConfig) {
    this._taskId = config.taskId;
    this._sessions = config.sessions ? config.sessions.map(cloneSessionTab) : [];
    this._selectedSessionId = config.selectedSessionId ?? null;
    this._onSessionSelect = config.onSessionSelect;
    this._onSessionStateChange = config.onSessionStateChange;
    this._onSessionAdded = config.onSessionAdded;
    this._onSessionRemoved = config.onSessionRemoved;
    this._onSubSessionCreated = config.onSubSessionCreated;

    // Sort sessions by index
    this._sessions.sort(compareSessionsByIndex);

    // Auto-select if selectedSessionId not provided and sessions exist
    if (this._selectedSessionId === null && this._sessions.length > 0) {
      // Select the active session if one exists, otherwise the first session
      const activeSession = findActiveSession(this._sessions);
      const firstSession = this._sessions[0];
      this._selectedSessionId = activeSession?.id ?? firstSession?.id ?? null;
    }

    // Validate selected session exists
    if (
      this._selectedSessionId !== null &&
      !sessionExists(this._sessions, this._selectedSessionId)
    ) {
      const firstSession = this._sessions[0];
      this._selectedSessionId = this._sessions.length > 0 && firstSession ? firstSession.id : null;
    }
  }

  // ---------------------------------------------------------------------------
  // Identity Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the task ID that owns these sessions.
   */
  get taskId(): string {
    return this._taskId;
  }

  /**
   * Sets the task ID.
   *
   * @param id - New task ID
   */
  setTaskId(id: string): void {
    this._taskId = id;
  }

  // ---------------------------------------------------------------------------
  // Session List Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets a copy of all sessions, sorted by index.
   */
  get sessions(): SessionTab[] {
    return this._sessions.map(cloneSessionTab);
  }

  /**
   * Gets the number of sessions.
   */
  get sessionCount(): number {
    return this._sessions.length;
  }

  /**
   * Gets whether there are any sessions.
   */
  get hasSessions(): boolean {
    return this._sessions.length > 0;
  }

  /**
   * Gets whether there are multiple sessions.
   */
  get hasMultipleSessions(): boolean {
    return this._sessions.length > 1;
  }

  /**
   * Gets the first session, or undefined if none.
   */
  get firstSession(): SessionTab | undefined {
    const first = this._sessions[0];
    if (!first) {
      return undefined;
    }
    return cloneSessionTab(first);
  }

  /**
   * Gets the last session, or undefined if none.
   */
  get lastSession(): SessionTab | undefined {
    const last = this._sessions[this._sessions.length - 1];
    if (!last) {
      return undefined;
    }
    return cloneSessionTab(last);
  }

  // ---------------------------------------------------------------------------
  // Session States (Map Access)
  // ---------------------------------------------------------------------------

  /**
   * Gets a map of session ID to status.
   */
  get sessionStates(): Map<string, SessionTabStatus> {
    const states = new Map<string, SessionTabStatus>();
    for (const session of this._sessions) {
      states.set(session.id, session.status);
    }
    return states;
  }

  /**
   * Gets a session's status by ID.
   *
   * @param sessionId - Session ID to look up
   * @returns The session's status, or undefined if not found
   */
  getSessionState(sessionId: string): SessionTabStatus | undefined {
    const session = this._sessions.find(s => s.id === sessionId);
    return session?.status;
  }

  // ---------------------------------------------------------------------------
  // Selection Accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently selected session ID.
   */
  get selectedSessionId(): string | null {
    return this._selectedSessionId;
  }

  /**
   * Gets the currently selected session.
   */
  get selectedSession(): SessionTab | undefined {
    if (this._selectedSessionId === null) {
      return undefined;
    }
    const session = this._sessions.find(s => s.id === this._selectedSessionId);
    return session ? cloneSessionTab(session) : undefined;
  }

  /**
   * Gets the index of the selected session (1-based), or null if none selected.
   */
  get selectedSessionIndex(): number | null {
    if (this._selectedSessionId === null) {
      return null;
    }
    const session = this._sessions.find(s => s.id === this._selectedSessionId);
    return session?.index ?? null;
  }

  /**
   * Gets whether a session is selected.
   */
  get hasSelection(): boolean {
    return this._selectedSessionId !== null;
  }

  /**
   * Checks if a specific session is selected.
   *
   * @param sessionId - Session ID to check
   * @returns True if the session is selected
   */
  isSelected(sessionId: string): boolean {
    return this._selectedSessionId === sessionId;
  }

  /**
   * Checks if the selected session is the first session.
   */
  get isFirstSelected(): boolean {
    if (this._selectedSessionId === null || this._sessions.length === 0) {
      return false;
    }
    const first = this._sessions[0];
    return first !== undefined && first.id === this._selectedSessionId;
  }

  /**
   * Checks if the selected session is the last session.
   */
  get isLastSelected(): boolean {
    if (this._selectedSessionId === null || this._sessions.length === 0) {
      return false;
    }
    const last = this._sessions[this._sessions.length - 1];
    return last !== undefined && last.id === this._selectedSessionId;
  }

  // ---------------------------------------------------------------------------
  // Status Counts
  // ---------------------------------------------------------------------------

  /**
   * Gets counts of sessions by status.
   */
  get statusCounts(): Map<SessionTabStatus, number> {
    return countSessionsByStatus(this._sessions);
  }

  /**
   * Gets the count of completed sessions.
   */
  get completedCount(): number {
    return this._sessions.filter(s => s.status === 'completed').length;
  }

  /**
   * Gets the count of active sessions.
   */
  get activeCount(): number {
    return this._sessions.filter(s => s.status === 'active').length;
  }

  /**
   * Gets the count of failed sessions.
   */
  get failedCount(): number {
    return this._sessions.filter(s => s.status === 'failed').length;
  }

  /**
   * Gets the count of queued sessions.
   */
  get queuedCount(): number {
    return this._sessions.filter(s => s.status === 'queued').length;
  }

  /**
   * Gets whether there is an active session.
   */
  get hasActiveSession(): boolean {
    return this._sessions.some(s => s.status === 'active');
  }

  /**
   * Gets the currently active session, or undefined if none.
   */
  get activeSession(): SessionTab | undefined {
    const active = findActiveSession(this._sessions);
    return active ? cloneSessionTab(active) : undefined;
  }

  /**
   * Gets whether there are any failed sessions.
   */
  get hasFailedSession(): boolean {
    return this._sessions.some(s => s.status === 'failed');
  }

  /**
   * Gets whether all sessions are completed.
   */
  get allCompleted(): boolean {
    return this._sessions.length > 0 && this._sessions.every(s => s.status === 'completed');
  }

  /**
   * Gets whether all sessions are in a terminal state (completed or failed).
   */
  get allTerminal(): boolean {
    return (
      this._sessions.length > 0 && this._sessions.every(s => isTerminalSessionStatus(s.status))
    );
  }

  // ---------------------------------------------------------------------------
  // Session Selection Methods
  // ---------------------------------------------------------------------------

  /**
   * Selects a session by ID.
   *
   * @param sessionId - Session ID to select
   * @returns True if selection changed, false if session not found or already selected
   */
  selectSession(sessionId: string): boolean {
    // Check if session exists
    if (!sessionExists(this._sessions, sessionId)) {
      return false;
    }

    // Check if already selected
    if (this._selectedSessionId === sessionId) {
      return false;
    }

    this._selectedSessionId = sessionId;

    // Trigger callback
    if (this._onSessionSelect) {
      this._onSessionSelect(sessionId);
    }

    return true;
  }

  /**
   * Selects a session by index (1-based).
   *
   * @param index - 1-based index to select
   * @returns True if selection changed, false if index not found
   */
  selectSessionByIndex(index: number): boolean {
    const session = findSessionByIndex(this._sessions, index);
    if (!session) {
      return false;
    }
    return this.selectSession(session.id);
  }

  /**
   * Selects the first session.
   *
   * @returns True if selection changed
   */
  selectFirst(): boolean {
    const first = this._sessions[0];
    if (!first) {
      return false;
    }
    return this.selectSession(first.id);
  }

  /**
   * Selects the last session.
   *
   * @returns True if selection changed
   */
  selectLast(): boolean {
    const last = this._sessions[this._sessions.length - 1];
    if (!last) {
      return false;
    }
    return this.selectSession(last.id);
  }

  /**
   * Selects the previous session (lower index).
   *
   * @returns True if selection changed
   */
  selectPrevious(): boolean {
    if (this._selectedSessionId === null || this._sessions.length <= 1) {
      return false;
    }

    const previous = getPreviousSession(this._sessions, this._selectedSessionId);
    if (!previous) {
      return false;
    }

    return this.selectSession(previous.id);
  }

  /**
   * Selects the next session (higher index).
   *
   * @returns True if selection changed
   */
  selectNext(): boolean {
    if (this._selectedSessionId === null || this._sessions.length <= 1) {
      return false;
    }

    const next = getNextSession(this._sessions, this._selectedSessionId);
    if (!next) {
      return false;
    }

    return this.selectSession(next.id);
  }

  /**
   * Selects the currently active session.
   *
   * @returns True if an active session was selected
   */
  selectActive(): boolean {
    const active = findActiveSession(this._sessions);
    if (!active) {
      return false;
    }
    return this.selectSession(active.id);
  }

  /**
   * Clears the selection.
   */
  clearSelection(): void {
    this._selectedSessionId = null;
  }

  // ---------------------------------------------------------------------------
  // Session Management Methods
  // ---------------------------------------------------------------------------

  /**
   * Adds a new session.
   *
   * @param config - Configuration for the new session
   * @returns The created session, or null if ID already exists
   */
  addSession(config: AddSessionConfig): SessionTab | null {
    // Check for duplicate ID
    if (sessionExists(this._sessions, config.id)) {
      return null;
    }

    // Determine index
    const index = config.index ?? getNextSessionIndex(this._sessions);

    // Create session
    const session: SessionTab = {
      id: config.id,
      index,
      status: config.status ?? 'queued',
      label: config.label ?? generateDefaultSessionLabel(index),
    };

    // Add and sort
    this._sessions.push(session);
    this._sessions.sort(compareSessionsByIndex);

    // Trigger callback
    if (this._onSessionAdded) {
      this._onSessionAdded(cloneSessionTab(session));
    }

    // Auto-select if this is the first session
    if (this._sessions.length === 1) {
      this._selectedSessionId = session.id;
    }

    return cloneSessionTab(session);
  }

  /**
   * Removes a session by ID.
   *
   * @param sessionId - Session ID to remove
   * @returns True if session was removed
   */
  removeSession(sessionId: string): boolean {
    const index = this._sessions.findIndex(s => s.id === sessionId);
    if (index < 0) {
      return false;
    }

    // Remove session
    this._sessions.splice(index, 1);

    // Update selection if removed session was selected
    if (this._selectedSessionId === sessionId) {
      if (this._sessions.length === 0) {
        this._selectedSessionId = null;
      } else if (index < this._sessions.length) {
        // Select the session at the same position (or the last one)
        const nextSession = this._sessions[index];
        this._selectedSessionId = nextSession?.id ?? null;
      } else {
        const lastSession = this._sessions[this._sessions.length - 1];
        this._selectedSessionId = lastSession?.id ?? null;
      }
    }

    // Trigger callback
    if (this._onSessionRemoved) {
      this._onSessionRemoved(sessionId);
    }

    return true;
  }

  /**
   * Updates a session's state.
   *
   * @param sessionId - Session ID to update
   * @param newState - New status value
   * @returns True if state was updated
   */
  updateSessionState(sessionId: string, newState: SessionTabStatus): boolean {
    const session = this._sessions.find(s => s.id === sessionId);
    if (!session) {
      return false;
    }

    // Check if actually changed
    if (session.status === newState) {
      return false;
    }

    session.status = newState;

    // Trigger callback
    if (this._onSessionStateChange) {
      this._onSessionStateChange(sessionId, newState);
    }

    return true;
  }

  /**
   * Updates a session's label.
   *
   * @param sessionId - Session ID to update
   * @param newLabel - New label value
   * @returns True if label was updated
   */
  updateSessionLabel(sessionId: string, newLabel: string): boolean {
    const session = this._sessions.find(s => s.id === sessionId);
    if (!session) {
      return false;
    }

    session.label = newLabel;
    return true;
  }

  /**
   * Reorders sessions based on new index values.
   *
   * @param newOrder - Array of { id, index } pairs
   */
  reorderSessions(newOrder: Array<{ id: string; index: number }>): void {
    for (const { id, index } of newOrder) {
      const session = this._sessions.find(s => s.id === id);
      if (session) {
        session.index = index;
      }
    }
    this._sessions.sort(compareSessionsByIndex);
  }

  /**
   * Clears all sessions.
   */
  clearSessions(): void {
    this._sessions = [];
    this._selectedSessionId = null;
  }

  /**
   * Replaces all sessions with a new list.
   *
   * @param sessions - New session list
   * @param preserveSelection - Whether to preserve selection if possible
   */
  setSessions(sessions: SessionTab[], preserveSelection = true): void {
    const previousSelection = this._selectedSessionId;

    this._sessions = sessions.map(cloneSessionTab);
    this._sessions.sort(compareSessionsByIndex);

    // Handle selection
    if (
      preserveSelection &&
      previousSelection !== null &&
      sessionExists(this._sessions, previousSelection)
    ) {
      this._selectedSessionId = previousSelection;
    } else if (this._sessions.length > 0) {
      // Select active session or first session
      const active = findActiveSession(this._sessions);
      const firstSession = this._sessions[0];
      this._selectedSessionId = active?.id ?? firstSession?.id ?? null;
    } else {
      this._selectedSessionId = null;
    }
  }

  // ---------------------------------------------------------------------------
  // Lookup Methods
  // ---------------------------------------------------------------------------

  /**
   * Gets a session by ID.
   *
   * @param sessionId - Session ID to find
   * @returns The session, or undefined if not found
   */
  getSession(sessionId: string): SessionTab | undefined {
    const session = this._sessions.find(s => s.id === sessionId);
    return session ? cloneSessionTab(session) : undefined;
  }

  /**
   * Gets a session by index.
   *
   * @param index - 1-based index to find
   * @returns The session, or undefined if not found
   */
  getSessionByIndex(index: number): SessionTab | undefined {
    const session = findSessionByIndex(this._sessions, index);
    return session ? cloneSessionTab(session) : undefined;
  }

  /**
   * Checks if a session exists.
   *
   * @param sessionId - Session ID to check
   * @returns True if the session exists
   */
  hasSession(sessionId: string): boolean {
    return sessionExists(this._sessions, sessionId);
  }

  /**
   * Gets the index of a session by ID.
   *
   * @param sessionId - Session ID to find
   * @returns The session's index, or undefined if not found
   */
  getIndexOf(sessionId: string): number | undefined {
    const session = this._sessions.find(s => s.id === sessionId);
    return session?.index;
  }

  // ---------------------------------------------------------------------------
  // Callback Management
  // ---------------------------------------------------------------------------

  /**
   * Sets the session select callback.
   *
   * @param callback - New callback
   */
  setOnSessionSelect(callback: ((sessionId: string) => void) | undefined): void {
    this._onSessionSelect = callback;
  }

  /**
   * Sets the session state change callback.
   *
   * @param callback - New callback
   */
  setOnSessionStateChange(
    callback: ((sessionId: string, newState: SessionTabStatus) => void) | undefined,
  ): void {
    this._onSessionStateChange = callback;
  }

  /**
   * Sets the session added callback.
   *
   * @param callback - New callback
   */
  setOnSessionAdded(callback: ((session: SessionTab) => void) | undefined): void {
    this._onSessionAdded = callback;
  }

  /**
   * Sets the session removed callback.
   *
   * @param callback - New callback
   */
  setOnSessionRemoved(callback: ((sessionId: string) => void) | undefined): void {
    this._onSessionRemoved = callback;
  }

  /**
   * Sets the sub-session created callback.
   *
   * @param callback - New callback
   */
  setOnSubSessionCreated(
    callback: ((session: SessionTab, parentId: string) => void) | undefined,
  ): void {
    this._onSubSessionCreated = callback;
  }

  // ---------------------------------------------------------------------------
  // Sub-Session Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the parent session of the selected session.
   *
   * @returns The parent session, or undefined if the selected session is a root
   */
  get parentSession(): SessionTab | undefined {
    if (!this._selectedSessionId) {
      return undefined;
    }
    const parent = getParentSession(this._sessions, this._selectedSessionId);
    return parent ? cloneSessionTab(parent) : undefined;
  }

  /**
   * Gets child sessions of the selected session.
   *
   * @returns Array of child sessions
   */
  get childSessions(): SessionTab[] {
    if (!this._selectedSessionId) {
      return [];
    }
    return getChildSessions(this._sessions, this._selectedSessionId).map(cloneSessionTab);
  }

  /**
   * Gets sibling sessions (including the selected session).
   *
   * @returns Array of sibling sessions
   */
  get siblings(): SessionTab[] {
    if (!this._selectedSessionId) {
      return [];
    }
    return getSiblingSessions(this._sessions, this._selectedSessionId).map(cloneSessionTab);
  }

  /**
   * Gets the breadcrumb path from root to the selected session.
   *
   * @returns Array of sessions from root to current
   */
  get breadcrumbPath(): SessionTab[] {
    if (!this._selectedSessionId) {
      return [];
    }
    return buildSessionPath(this._sessions, this._selectedSessionId).map(cloneSessionTab);
  }

  /**
   * Gets the depth of the selected session in the hierarchy.
   *
   * @returns Depth level (0 for root), or 0 if no selection
   */
  get selectedSessionDepth(): number {
    if (!this._selectedSessionId) {
      return 0;
    }
    return calculateSessionDepth(this._sessions, this._selectedSessionId);
  }

  /**
   * Checks if the selected session is a sub-session (has a parent).
   */
  get isSubSession(): boolean {
    return this.selectedSessionDepth > 0;
  }

  /**
   * Checks if the selected session has children.
   */
  get selectedHasChildren(): boolean {
    if (!this._selectedSessionId) {
      return false;
    }
    return hasChildrenSessions(this._sessions, this._selectedSessionId);
  }

  /**
   * Creates a sub-session from the selected session with new instructions.
   *
   * This method:
   * - Creates a new session as a child of the current selected session
   * - Auto-generates a name from the instructions (first ~40 chars)
   * - Sets the appropriate depth and parent references
   * - Optionally preserves the parent session state
   *
   * @param config - Sub-session configuration
   * @returns The created session, or null if creation failed
   */
  createSubSession(config: CreateSubSessionConfig): SessionTab | null {
    // Validate parent exists
    if (!sessionExists(this._sessions, config.parentId)) {
      return null;
    }

    const parentSession = this._sessions.find(s => s.id === config.parentId);
    if (!parentSession) {
      return null;
    }

    // Generate session ID if not provided
    const sessionId = config.sessionId ?? generateSubSessionId(config.parentId);

    // Check for duplicate ID
    if (sessionExists(this._sessions, sessionId)) {
      return null;
    }

    // Calculate depth
    const parentDepth = parentSession.depth ?? 0;
    const newDepth = parentDepth + 1;

    // Generate label from instructions if not provided
    const label = config.label ?? generateSessionNameFromPrompt(config.instructions);

    // Determine next index
    const index = getNextSessionIndex(this._sessions);

    // Create the session
    const session: SessionTab = {
      id: sessionId,
      index,
      status: 'queued',
      label,
      parentId: config.parentId,
      depth: newDepth,
      branchingPrompt: config.instructions,
      forkPoint: config.forkPoint,
      createdAt: new Date().toISOString(),
    };

    // Add to sessions list
    this._sessions.push(session);
    this._sessions.sort(compareSessionsByIndex);

    // Trigger callbacks
    if (this._onSessionAdded) {
      this._onSessionAdded(cloneSessionTab(session));
    }

    if (this._onSubSessionCreated) {
      this._onSubSessionCreated(cloneSessionTab(session), config.parentId);
    }

    return cloneSessionTab(session);
  }

  /**
   * Gets parent session by ID.
   *
   * @param sessionId - Session ID to find parent for
   * @returns The parent session, or undefined
   */
  getParentOf(sessionId: string): SessionTab | undefined {
    const parent = getParentSession(this._sessions, sessionId);
    return parent ? cloneSessionTab(parent) : undefined;
  }

  /**
   * Gets child sessions by parent ID.
   *
   * @param parentId - Parent session ID
   * @returns Array of child sessions
   */
  getChildrenOf(parentId: string): SessionTab[] {
    return getChildSessions(this._sessions, parentId).map(cloneSessionTab);
  }

  /**
   * Gets sibling sessions by session ID.
   *
   * @param sessionId - Session ID to find siblings for
   * @returns Array of sibling sessions
   */
  getSiblingsOf(sessionId: string): SessionTab[] {
    return getSiblingSessions(this._sessions, sessionId).map(cloneSessionTab);
  }

  /**
   * Gets the breadcrumb path to a session.
   *
   * @param sessionId - Target session ID
   * @returns Array of sessions from root to target
   */
  getPathTo(sessionId: string): SessionTab[] {
    return buildSessionPath(this._sessions, sessionId).map(cloneSessionTab);
  }

  /**
   * Gets the depth of a session.
   *
   * @param sessionId - Session ID to check
   * @returns Depth level (0 for root)
   */
  getDepthOf(sessionId: string): number {
    return calculateSessionDepth(this._sessions, sessionId);
  }

  /**
   * Gets all descendant sessions.
   *
   * @param sessionId - Root session ID
   * @returns Array of all descendant sessions
   */
  getDescendantsOf(sessionId: string): SessionTab[] {
    return getDescendantSessions(this._sessions, sessionId).map(cloneSessionTab);
  }

  /**
   * Navigates to the parent of the selected session.
   *
   * @returns True if navigation occurred
   */
  navigateToParent(): boolean {
    const parent = this.parentSession;
    if (parent) {
      return this.selectSession(parent.id);
    }
    return false;
  }

  /**
   * Gets the root session (first session with no parent).
   */
  get rootSession(): SessionTab | undefined {
    const root = this._sessions.find(s => !s.parentId || s.depth === 0);
    return root ? cloneSessionTab(root) : undefined;
  }

  /**
   * Navigates to the root session.
   *
   * @returns True if navigation occurred
   */
  navigateToRoot(): boolean {
    const root = this.rootSession;
    if (root) {
      return this.selectSession(root.id);
    }
    return false;
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    const parts: string[] = [];
    parts.push(`Task ${this._taskId}`);
    parts.push(`${this._sessions.length} session(s)`);

    if (this._selectedSessionId) {
      const selected = this._sessions.find(s => s.id === this._selectedSessionId);
      if (selected) {
        parts.push(`selected: ${selected.label} (${selected.status})`);
      }
    }

    const counts = this.statusCounts;
    const statusParts: string[] = [];
    if ((counts.get('completed') ?? 0) > 0)
      statusParts.push(`${counts.get('completed')} completed`);
    if ((counts.get('active') ?? 0) > 0) statusParts.push(`${counts.get('active')} active`);
    if ((counts.get('failed') ?? 0) > 0) statusParts.push(`${counts.get('failed')} failed`);
    if ((counts.get('queued') ?? 0) > 0) statusParts.push(`${counts.get('queued')} queued`);

    if (statusParts.length > 0) {
      parts.push(statusParts.join(', '));
    }

    return parts.join(' | ');
  }
}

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
  return {
    id: session.id,
    index: session.index,
    status: session.status,
    label: session.label,
  };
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

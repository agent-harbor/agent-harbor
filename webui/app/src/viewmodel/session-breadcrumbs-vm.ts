/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Session Breadcrumbs ViewModel
 *
 * Manages state for the session breadcrumbs navigation component. Provides
 * the breadcrumb path, sibling sessions, and navigation capabilities for
 * sub-session hierarchies.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. The View layer handles actual
 * rendering, animations, icons, and visual effects.
 *
 * **Key Features**:
 * - Breadcrumb path from root to current session
 * - Sibling session discovery for dropdown navigation
 * - Sub-session tree management
 * - Auto-generated session names from branching prompts
 * - Parent session state preservation
 *
 * **Usage**:
 * ```typescript
 * const vm = new SessionBreadcrumbsVM({
 *   workspaceName: 'my-project',
 *   sessions: [
 *     { id: 'session-1', name: 'Main', parentId: null, depth: 0 },
 *     { id: 'session-2', name: 'Fix auth', parentId: 'session-1', depth: 1 },
 *     { id: 'session-3', name: 'Add tests', parentId: 'session-1', depth: 1 },
 *   ],
 *   currentSessionId: 'session-2',
 *   onNavigate: (sessionId) => router.push(`/sessions/${sessionId}`),
 *   onWorkspaceClick: () => router.push('/tasks'),
 * });
 *
 * vm.breadcrumbPath;  // [{ id: 'session-1', name: 'Main', ... }, { id: 'session-2', name: 'Fix auth', ... }]
 * vm.siblings;        // [{ id: 'session-2', name: 'Fix auth' }, { id: 'session-3', name: 'Add tests' }]
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Information about a session in the hierarchy.
 */
export interface SessionInfo {
  /** Unique session identifier */
  id: string;
  /** Display name for the session */
  name: string;
  /** Parent session ID (null for root sessions) */
  parentId: string | null;
  /** Depth level in the tree (0 = root) */
  depth: number;
  /** Original branching prompt that created this session */
  branchingPrompt?: string;
  /** Timestamp when the session was created */
  createdAt?: string;
  /** Whether this session has child sessions */
  hasChildren?: boolean;
}

/**
 * Session path entry for breadcrumb display.
 */
export interface BreadcrumbEntry {
  /** Unique session identifier */
  id: string;
  /** Display name for the session */
  name: string;
  /** Whether this is the currently active session */
  isActive: boolean;
  /** Depth level in the hierarchy */
  depth: number;
}

/**
 * Configuration for the SessionBreadcrumbsVM.
 */
export interface SessionBreadcrumbsVMConfig {
  /** Name of the workspace */
  workspaceName: string;
  /** All sessions in the task (flat list with parent references) */
  sessions: SessionInfo[];
  /** Currently active session ID */
  currentSessionId: string;
  /** Callback when a session is selected for navigation */
  onNavigate?: (sessionId: string) => void;
  /** Callback when the workspace link is clicked */
  onWorkspaceClick?: () => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/** Maximum length for auto-generated session names */
export const MAX_SESSION_NAME_LENGTH = 40;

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

  if (cleaned.length <= MAX_SESSION_NAME_LENGTH) {
    return cleaned;
  }

  // Truncate at word boundary if possible
  const truncated = cleaned.slice(0, MAX_SESSION_NAME_LENGTH);
  const lastSpace = truncated.lastIndexOf(' ');

  if (lastSpace > MAX_SESSION_NAME_LENGTH * 0.6) {
    return truncated.slice(0, lastSpace) + '...';
  }

  return truncated + '...';
}

/**
 * Builds the path from root to a given session.
 *
 * @param sessions - All sessions in the hierarchy
 * @param targetId - The session ID to build path to
 * @returns Array of session IDs from root to target, empty if session not found
 */
export function buildPathToSession(sessions: SessionInfo[], targetId: string): string[] {
  const sessionMap = new Map(sessions.map(s => [s.id, s]));
  const path: string[] = [];

  let currentId: string | null = targetId;
  while (currentId !== null) {
    const session = sessionMap.get(currentId);
    if (!session) {
      // Session not found, return empty path if this is the target
      // or break if we're traversing parents
      if (currentId === targetId) {
        return [];
      }
      break;
    }
    path.unshift(currentId);
    currentId = session.parentId ?? null;
  }

  return path;
}

/**
 * Gets all sibling sessions (sessions with the same parent).
 *
 * @param sessions - All sessions in the hierarchy
 * @param sessionId - The session to find siblings for
 * @returns Array of sibling sessions (including the session itself)
 */
export function getSiblings(sessions: SessionInfo[], sessionId: string): SessionInfo[] {
  const sessionMap = new Map(sessions.map(s => [s.id, s]));
  const session = sessionMap.get(sessionId);

  if (!session) {
    return [];
  }

  const parentId = session.parentId;
  return sessions
    .filter(s => s.parentId === parentId)
    .sort((a, b) => {
      // Sort by creation time if available
      if (a.createdAt && b.createdAt) {
        return a.createdAt.localeCompare(b.createdAt);
      }
      return a.name.localeCompare(b.name);
    });
}

/**
 * Gets all child sessions of a given session.
 *
 * @param sessions - All sessions in the hierarchy
 * @param parentId - The parent session ID
 * @returns Array of child sessions
 */
export function getChildren(sessions: SessionInfo[], parentId: string): SessionInfo[] {
  return sessions
    .filter(s => s.parentId === parentId)
    .sort((a, b) => {
      if (a.createdAt && b.createdAt) {
        return a.createdAt.localeCompare(b.createdAt);
      }
      return a.name.localeCompare(b.name);
    });
}

/**
 * Finds the root session (depth 0) in the hierarchy.
 *
 * @param sessions - All sessions in the hierarchy
 * @returns The root session, or undefined if not found
 */
export function findRootSession(sessions: SessionInfo[]): SessionInfo | undefined {
  return sessions.find(s => s.parentId === null || s.depth === 0);
}

/**
 * Calculates the depth of a session from its ancestors.
 *
 * @param sessions - All sessions in the hierarchy
 * @param sessionId - The session to calculate depth for
 * @returns The depth level (0 for root)
 */
export function calculateSessionDepth(sessions: SessionInfo[], sessionId: string): number {
  const path = buildPathToSession(sessions, sessionId);
  return path.length - 1;
}

/**
 * Checks if a session has any children.
 *
 * @param sessions - All sessions in the hierarchy
 * @param sessionId - The session to check
 * @returns True if the session has children
 */
export function hasChildren(sessions: SessionInfo[], sessionId: string): boolean {
  return sessions.some(s => s.parentId === sessionId);
}

/**
 * Gets all descendant sessions (children, grandchildren, etc.).
 *
 * @param sessions - All sessions in the hierarchy
 * @param sessionId - The root session ID
 * @returns Array of all descendant sessions
 */
export function getDescendants(sessions: SessionInfo[], sessionId: string): SessionInfo[] {
  const descendants: SessionInfo[] = [];
  const queue = [sessionId];

  while (queue.length > 0) {
    const currentId = queue.shift()!;
    const children = getChildren(sessions, currentId);

    for (const child of children) {
      descendants.push(child);
      queue.push(child.id);
    }
  }

  return descendants;
}

/**
 * Validates the session hierarchy for consistency.
 *
 * @param sessions - Sessions to validate
 * @returns Array of validation error messages (empty if valid)
 */
export function validateSessionHierarchy(sessions: SessionInfo[]): string[] {
  const errors: string[] = [];
  const sessionIds = new Set(sessions.map(s => s.id));

  for (const session of sessions) {
    // Check for missing parent reference
    if (session.parentId !== null && !sessionIds.has(session.parentId)) {
      errors.push(`Session "${session.id}" references non-existent parent "${session.parentId}"`);
    }

    // Check for depth consistency
    if (session.parentId === null && session.depth !== 0) {
      errors.push(`Root session "${session.id}" has non-zero depth ${session.depth}`);
    }
  }

  // Check for multiple roots (optional - some hierarchies may allow this)
  const roots = sessions.filter(s => s.parentId === null);
  if (roots.length > 1) {
    errors.push(`Multiple root sessions found: ${roots.map(r => r.id).join(', ')}`);
  }

  return errors;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Session Breadcrumbs component.
 *
 * Manages:
 * - Workspace name
 * - Session hierarchy
 * - Current session tracking
 * - Breadcrumb path computation
 * - Sibling session discovery
 * - Navigation callbacks
 *
 * This ViewModel exposes semantic state rather than presentation values.
 * The View layer handles all visual mapping (icons, colors, styling).
 */
export class SessionBreadcrumbsVM {
  private _workspaceName: string;
  private _sessions: SessionInfo[];
  private _currentSessionId: string;
  private _onNavigate: ((sessionId: string) => void) | undefined;
  private _onWorkspaceClick: (() => void) | undefined;

  /**
   * Creates a new SessionBreadcrumbsVM instance.
   *
   * @param config - Configuration for the breadcrumbs
   */
  constructor(config: SessionBreadcrumbsVMConfig) {
    this._workspaceName = config.workspaceName;
    this._sessions = [...config.sessions];
    this._currentSessionId = config.currentSessionId;
    this._onNavigate = config.onNavigate;
    this._onWorkspaceClick = config.onWorkspaceClick;
  }

  // ---------------------------------------------------------------------------
  // Basic Accessors
  // ---------------------------------------------------------------------------

  /** Gets the workspace name. */
  get workspaceName(): string {
    return this._workspaceName;
  }

  /** Sets the workspace name. */
  setWorkspaceName(name: string): void {
    this._workspaceName = name;
  }

  /** Gets all sessions in the hierarchy. */
  get sessions(): SessionInfo[] {
    return [...this._sessions];
  }

  /** Gets the number of sessions. */
  get sessionCount(): number {
    return this._sessions.length;
  }

  /** Gets the currently active session ID. */
  get currentSessionId(): string {
    return this._currentSessionId;
  }

  /** Gets the currently active session. */
  get currentSession(): SessionInfo | undefined {
    return this._sessions.find(s => s.id === this._currentSessionId);
  }

  // ---------------------------------------------------------------------------
  // Breadcrumb Path
  // ---------------------------------------------------------------------------

  /**
   * Gets the breadcrumb path from root to current session.
   *
   * @returns Array of BreadcrumbEntry objects
   */
  get breadcrumbPath(): BreadcrumbEntry[] {
    const pathIds = buildPathToSession(this._sessions, this._currentSessionId);
    const sessionMap = new Map(this._sessions.map(s => [s.id, s]));

    return pathIds.map(id => {
      const session = sessionMap.get(id);
      if (!session) {
        return {
          id,
          name: 'Unknown',
          isActive: id === this._currentSessionId,
          depth: 0,
        };
      }

      return {
        id: session.id,
        name: session.name,
        isActive: session.id === this._currentSessionId,
        depth: session.depth,
      };
    });
  }

  /**
   * Gets the depth of the current session in the hierarchy.
   */
  get currentDepth(): number {
    return calculateSessionDepth(this._sessions, this._currentSessionId);
  }

  /**
   * Checks if the current session is a sub-session (depth > 0).
   */
  get isSubSession(): boolean {
    return this.currentDepth > 0;
  }

  // ---------------------------------------------------------------------------
  // Sibling and Hierarchy Navigation
  // ---------------------------------------------------------------------------

  /**
   * Gets sibling sessions (same parent as current session).
   *
   * @returns Array of sibling SessionInfo objects
   */
  get siblings(): SessionInfo[] {
    return getSiblings(this._sessions, this._currentSessionId);
  }

  /**
   * Gets the number of siblings (including current session).
   */
  get siblingCount(): number {
    return this.siblings.length;
  }

  /**
   * Checks if there are multiple siblings (for showing dropdown).
   */
  get hasMultipleSiblings(): boolean {
    return this.siblingCount > 1;
  }

  /**
   * Gets the parent session of the current session.
   */
  get parentSession(): SessionInfo | undefined {
    const current = this.currentSession;
    if (!current || !current.parentId) {
      return undefined;
    }
    return this._sessions.find(s => s.id === current.parentId);
  }

  /**
   * Gets child sessions of the current session.
   */
  get childSessions(): SessionInfo[] {
    return getChildren(this._sessions, this._currentSessionId);
  }

  /**
   * Checks if the current session has children.
   */
  get hasChildSessions(): boolean {
    return this.childSessions.length > 0;
  }

  /**
   * Gets the root session of the hierarchy.
   */
  get rootSession(): SessionInfo | undefined {
    return findRootSession(this._sessions);
  }

  // ---------------------------------------------------------------------------
  // Session Management
  // ---------------------------------------------------------------------------

  /**
   * Sets the current session ID.
   *
   * @param sessionId - The new current session ID
   */
  setCurrentSession(sessionId: string): void {
    if (this._sessions.some(s => s.id === sessionId)) {
      this._currentSessionId = sessionId;
    }
  }

  /**
   * Adds a new session to the hierarchy.
   *
   * @param session - The session to add
   */
  addSession(session: SessionInfo): void {
    if (!this._sessions.some(s => s.id === session.id)) {
      this._sessions.push(session);
    }
  }

  /**
   * Creates and adds a sub-session from a branching prompt.
   *
   * @param parentId - The parent session ID
   * @param branchingPrompt - The prompt that triggered the branch
   * @param sessionId - The new session ID
   * @returns The created SessionInfo
   */
  createSubSession(parentId: string, branchingPrompt: string, sessionId: string): SessionInfo {
    const parent = this._sessions.find(s => s.id === parentId);
    const parentDepth = parent?.depth ?? 0;

    const newSession: SessionInfo = {
      id: sessionId,
      name: generateSessionNameFromPrompt(branchingPrompt),
      parentId: parentId,
      depth: parentDepth + 1,
      branchingPrompt: branchingPrompt,
      createdAt: new Date().toISOString(),
      hasChildren: false,
    };

    this.addSession(newSession);

    // Update parent's hasChildren flag
    if (parent) {
      parent.hasChildren = true;
    }

    return newSession;
  }

  /**
   * Removes a session from the hierarchy.
   *
   * Note: This does NOT remove child sessions. Use with caution.
   *
   * @param sessionId - The session ID to remove
   */
  removeSession(sessionId: string): void {
    const index = this._sessions.findIndex(s => s.id === sessionId);
    if (index >= 0) {
      this._sessions.splice(index, 1);
    }
  }

  /**
   * Updates a session's information.
   *
   * @param sessionId - The session ID to update
   * @param updates - Partial session info to apply
   */
  updateSession(sessionId: string, updates: Partial<SessionInfo>): void {
    const session = this._sessions.find(s => s.id === sessionId);
    if (session) {
      Object.assign(session, updates);
    }
  }

  /**
   * Replaces all sessions with a new list.
   *
   * @param sessions - The new session list
   */
  setSessions(sessions: SessionInfo[]): void {
    this._sessions = [...sessions];
  }

  // ---------------------------------------------------------------------------
  // Navigation
  // ---------------------------------------------------------------------------

  /**
   * Navigates to a session.
   *
   * @param sessionId - The session ID to navigate to
   */
  navigateToSession(sessionId: string): void {
    if (this._onNavigate) {
      this._onNavigate(sessionId);
    }
  }

  /**
   * Navigates to the workspace (task list).
   */
  navigateToWorkspace(): void {
    if (this._onWorkspaceClick) {
      this._onWorkspaceClick();
    }
  }

  /**
   * Navigates to the parent session.
   *
   * @returns True if navigation occurred
   */
  navigateToParent(): boolean {
    const parent = this.parentSession;
    if (parent) {
      this.navigateToSession(parent.id);
      return true;
    }
    return false;
  }

  /**
   * Navigates to the root session.
   *
   * @returns True if navigation occurred
   */
  navigateToRoot(): boolean {
    const root = this.rootSession;
    if (root) {
      this.navigateToSession(root.id);
      return true;
    }
    return false;
  }

  // ---------------------------------------------------------------------------
  // Callback Management
  // ---------------------------------------------------------------------------

  /**
   * Sets the navigation callback.
   *
   * @param callback - New callback
   */
  setOnNavigate(callback: ((sessionId: string) => void) | undefined): void {
    this._onNavigate = callback;
  }

  /**
   * Sets the workspace click callback.
   *
   * @param callback - New callback
   */
  setOnWorkspaceClick(callback: (() => void) | undefined): void {
    this._onWorkspaceClick = callback;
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
  getSession(sessionId: string): SessionInfo | undefined {
    return this._sessions.find(s => s.id === sessionId);
  }

  /**
   * Checks if a session exists.
   *
   * @param sessionId - Session ID to check
   * @returns True if the session exists
   */
  hasSession(sessionId: string): boolean {
    return this._sessions.some(s => s.id === sessionId);
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  /**
   * Validates the current session hierarchy.
   *
   * @returns Array of validation error messages (empty if valid)
   */
  validate(): string[] {
    return validateSessionHierarchy(this._sessions);
  }

  /**
   * Checks if the hierarchy is valid.
   *
   * @returns True if no validation errors
   */
  get isValid(): boolean {
    return this.validate().length === 0;
  }

  // ---------------------------------------------------------------------------
  // Summary
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary of the current state for debugging.
   */
  get summary(): string {
    const parts: string[] = [];
    parts.push(`Workspace: ${this._workspaceName}`);
    parts.push(`${this._sessions.length} session(s)`);
    parts.push(`Current: ${this._currentSessionId}`);
    parts.push(`Depth: ${this.currentDepth}`);
    parts.push(`Siblings: ${this.siblingCount}`);

    if (this.hasChildSessions) {
      parts.push(`Children: ${this.childSessions.length}`);
    }

    return parts.join(' | ');
  }
}

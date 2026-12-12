/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Session Breadcrumbs ViewModel
 *
 * Manages state for the session breadcrumbs navigation component. Sessions
 * within a task form a **directed acyclic graph (DAG)** — not a simple tree:
 *
 * - **Branching**: A session spawns children (e.g., implementation → reviewers)
 * - **Merging**: A session has multiple parents (e.g., supervisor merges impl + reviews)
 * - **Compaction**: Context-limited sessions spawn continuations (same logical session)
 * - **Parallel roots**: Multiple agents start independently on the same task
 *
 * **Architecture Pattern**: Pure ViewModel with no framework dependencies.
 * The View layer handles rendering, animations, icons, and visual effects.
 *
 * **Usage**:
 * ```typescript
 * const vm = new SessionBreadcrumbsVM({
 *   workspaceName: 'my-project',
 *   sessions: [
 *     { id: 's1', name: 'Manager', parentIds: [], role: 'manager', status: 'completed', depth: 0 },
 *     { id: 's2', name: 'Implementation', parentIds: ['s1'], role: 'implementation', status: 'running', depth: 1 },
 *     { id: 's2b', name: 'Implementation (cont)', parentIds: [], continuesFrom: 's2', role: 'implementation', status: 'running', depth: 1 },
 *     { id: 's3', name: 'Security Review', parentIds: ['s2'], role: 'reviewer', status: 'completed', depth: 2 },
 *     { id: 's4', name: 'Supervisor', parentIds: ['s2', 's3'], role: 'supervisor', status: 'running', depth: 2 },
 *   ],
 *   currentSessionId: 's2b',
 *   onNavigate: (sessionId) => router.push(`/sessions/${sessionId}`),
 *   onWorkspaceClick: () => router.push('/tasks'),
 * });
 *
 * vm.breadcrumbPath;   // canonical path from root to current
 * vm.sessionGraph;     // grouped DAG for the navigator dropdown
 * vm.isMergeNode('s4') // true — supervisor has 2 parents
 * ```
 */

import { format, t } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/** Session role in the orchestration loop. */
export type SessionRole =
  | 'manager'
  | 'startup'
  | 'implementation'
  | 'coordinator'
  | 'reviewer'
  | 'supervisor'
  | 'synthesizer'
  | 'research'
  | 'planning';

/**
 * Information about a session in the DAG.
 */
export interface SessionInfo {
  /** Unique session identifier */
  id: string;
  /** Display name for the session */
  name: string;
  /** All parent session IDs (empty for roots, multiple for merge nodes) */
  parentIds: string[];
  /** Depth level in the graph (0 = root) */
  depth: number;
  /** Original branching prompt that created this session */
  branchingPrompt?: string;
  /** Timestamp when the session was created */
  createdAt?: string;
  /** Whether this session has child sessions */
  hasChildren?: boolean;
  /** Session role in the orchestration */
  role?: SessionRole;
  /** Session status */
  status?: string;
  /**
   * If this session is a compaction continuation, the session it continues from.
   * Distinct from parentIds: continuations are the same logical session, not a fork.
   */
  continuesFrom?: string;
  /** The starting prompt injected after compaction (for inspection) */
  compactionPrompt?: string;
  /** Iteration number within the task loop */
  iteration?: number;

  // Legacy compatibility
  /** @deprecated Use parentIds instead. Kept for backward compatibility. */
  parentId?: string | null;
}

/**
 * Session path entry for breadcrumb display.
 */
export interface BreadcrumbEntry {
  id: string;
  name: string;
  isActive: boolean;
  depth: number;
  /** Compaction segment info: "2/3" means part 2 of 3 */
  compactionSegment?: string;
}

/**
 * A session with compaction continuations collapsed.
 */
export interface CollapsedSession {
  /** The first (origin) session in the chain */
  originSession: SessionInfo;
  /** IDs of all compaction continuations (including origin) */
  segmentIds: string[];
  /** The latest (most recent) session ID — what to navigate to by default */
  effectiveId: string;
  /** Display name */
  name: string;
  /** Role from the origin session */
  role?: SessionRole;
  /** Status of the latest segment */
  status?: string;
  /** Whether this is a merge node (any segment has multiple parents) */
  isMerge: boolean;
  /** Parent session names (for merge tooltip) */
  mergeParentNames?: string[];
  /** Child collapsed sessions */
  children: CollapsedSession[];
}

/**
 * A group of sessions organized by role.
 */
export interface SessionGraphGroup {
  role: SessionRole | 'unknown';
  label: string;
  sessions: CollapsedSession[];
}

/**
 * The full session graph for the navigator dropdown.
 */
export interface SessionGraphData {
  groups: SessionGraphGroup[];
  totalCount: number;
  rootIds: string[];
}

/**
 * Configuration for the SessionBreadcrumbsVM.
 */
export interface SessionBreadcrumbsVMConfig {
  workspaceName: string;
  sessions: SessionInfo[];
  currentSessionId: string;
  onNavigate?: (sessionId: string) => void;
  onWorkspaceClick?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

export const MAX_SESSION_NAME_LENGTH = 40;

/**
 * Display order and labels for role groups. Each label is a function, so it
 * is formatted in the current locale when the graph is built.
 */
const ROLE_GROUP_ORDER: Array<{ role: SessionRole | 'unknown'; label: () => string }> = [
  { role: 'manager', label: () => format(t({ ctx: 'session group' })`Manager`) },
  { role: 'startup', label: () => format(t({ ctx: 'session group' })`Start-Up`) },
  { role: 'implementation', label: () => format(t({ ctx: 'session group' })`Implementation`) },
  { role: 'coordinator', label: () => format(t({ ctx: 'session group' })`Coordination`) },
  { role: 'reviewer', label: () => format(t({ ctx: 'session group' })`Reviews`) },
  { role: 'supervisor', label: () => format(t({ ctx: 'session group' })`Supervision`) },
  { role: 'research', label: () => format(t({ ctx: 'session group' })`Research`) },
  { role: 'planning', label: () => format(t({ ctx: 'session group' })`Planning`) },
  { role: 'unknown', label: () => format(t({ ctx: 'session group' })`Other`) },
];

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Normalizes a SessionInfo, filling in parentIds from legacy parentId if needed.
 */
export function normalizeSession(session: SessionInfo): SessionInfo {
  if (!session.parentIds || session.parentIds.length === 0) {
    const legacyParent = session.parentId;
    return {
      ...session,
      parentIds: legacyParent ? [legacyParent] : [],
    };
  }
  return session;
}

/**
 * Gets the primary (canonical) parent ID — first element of parentIds.
 */
export function getPrimaryParentId(session: SessionInfo): string | null {
  return session.parentIds[0] ?? null;
}

/**
 * Generates a session name from a branching prompt.
 */
export function generateSessionNameFromPrompt(prompt: string): string {
  if (!prompt) return format(t({ ctx: 'session name' })`Untitled`);

  const cleaned = prompt.replace(/\s+/g, ' ').trim();
  if (cleaned.length <= MAX_SESSION_NAME_LENGTH) return cleaned;

  const truncated = cleaned.slice(0, MAX_SESSION_NAME_LENGTH);
  const lastSpace = truncated.lastIndexOf(' ');
  if (lastSpace > MAX_SESSION_NAME_LENGTH * 0.6) {
    return truncated.slice(0, lastSpace) + '...';
  }
  return truncated + '...';
}

/**
 * Builds the canonical path from root to a given session,
 * following the primary parent chain.
 */
export function buildPathToSession(sessions: SessionInfo[], targetId: string): string[] {
  const sessionMap = new Map(sessions.map(s => [s.id, s]));
  const path: string[] = [];
  const visited = new Set<string>();

  let currentId: string | null = targetId;
  while (currentId !== null) {
    if (visited.has(currentId)) break; // cycle guard
    visited.add(currentId);

    const session = sessionMap.get(currentId);
    if (!session) {
      if (currentId === targetId) return [];
      break;
    }

    // For compaction continuations, follow the chain back to origin
    if (session.continuesFrom) {
      currentId = session.continuesFrom;
      continue;
    }

    path.unshift(currentId);
    currentId = getPrimaryParentId(session);
  }

  return path;
}

/**
 * Gets all sibling sessions (sessions with the same primary parent).
 */
export function getSiblings(sessions: SessionInfo[], sessionId: string): SessionInfo[] {
  const session = sessions.find(s => s.id === sessionId);
  if (!session) return [];

  const parentId = getPrimaryParentId(session);
  return sessions
    .filter(s => getPrimaryParentId(s) === parentId && !s.continuesFrom)
    .sort((a, b) => {
      if (a.createdAt && b.createdAt) return a.createdAt.localeCompare(b.createdAt);
      return a.name.localeCompare(b.name);
    });
}

/**
 * Gets all child sessions of a given session (excluding compaction continuations).
 */
export function getChildren(sessions: SessionInfo[], parentId: string): SessionInfo[] {
  return sessions
    .filter(s => s.parentIds.includes(parentId) && !s.continuesFrom)
    .sort((a, b) => {
      if (a.createdAt && b.createdAt) return a.createdAt.localeCompare(b.createdAt);
      return a.name.localeCompare(b.name);
    });
}

/**
 * Finds all root sessions (no parents and not a compaction continuation).
 */
export function findRootSessions(sessions: SessionInfo[]): SessionInfo[] {
  return sessions.filter(s => s.parentIds.length === 0 && !s.continuesFrom);
}

/** @deprecated Use findRootSessions (plural) */
export function findRootSession(sessions: SessionInfo[]): SessionInfo | undefined {
  return findRootSessions(sessions)[0];
}

/**
 * Calculates the depth of a session from its ancestors.
 */
export function calculateSessionDepth(sessions: SessionInfo[], sessionId: string): number {
  const path = buildPathToSession(sessions, sessionId);
  return Math.max(0, path.length - 1);
}

/**
 * Checks if a session has any children.
 */
export function hasChildren(sessions: SessionInfo[], sessionId: string): boolean {
  return sessions.some(s => s.parentIds.includes(sessionId));
}

/**
 * Gets all descendant sessions.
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
 * Collects the compaction chain for a session.
 * Returns all segments in order (origin first, latest last).
 */
export function getCompactionChain(sessions: SessionInfo[], sessionId: string): SessionInfo[] {
  const sessionMap = new Map(sessions.map(s => [s.id, s]));

  // Walk back to origin
  let originId = sessionId;
  const visited = new Set<string>();
  while (true) {
    if (visited.has(originId)) break;
    visited.add(originId);
    const s = sessionMap.get(originId);
    if (!s || !s.continuesFrom) break;
    originId = s.continuesFrom;
  }

  // Walk forward from origin collecting chain
  const chain: SessionInfo[] = [];
  let currentId: string | null = originId;
  visited.clear();
  while (currentId) {
    if (visited.has(currentId)) break;
    visited.add(currentId);
    const s = sessionMap.get(currentId);
    if (!s) break;
    chain.push(s);
    // Find the continuation of this session
    const continuation = sessions.find(c => c.continuesFrom === currentId);
    currentId = continuation?.id ?? null;
  }

  return chain;
}

/**
 * Collapses compaction chains into single entries.
 * Returns a list of CollapsedSession objects (non-continuation sessions with their chains).
 */
export function collapseCompactionChains(
  sessions: SessionInfo[],
  allSessions: SessionInfo[],
): CollapsedSession[] {
  const sessionMap = new Map(allSessions.map(s => [s.id, s]));
  // Only process non-continuation sessions
  const origins = sessions.filter(s => !s.continuesFrom);

  return origins.map(origin => {
    const chain = getCompactionChain(allSessions, origin.id);
    const latest = chain.length > 0 ? chain[chain.length - 1]! : origin;
    const isMerge = chain.some(s => s.parentIds.length > 1);

    // Collect merge parent names
    let mergeParentNames: string[] | undefined;
    if (isMerge) {
      const mergeSession = chain.find(s => s.parentIds.length > 1)!;
      mergeParentNames = mergeSession.parentIds
        .map(pid => sessionMap.get(pid)?.name ?? pid)
        .filter(Boolean);
    }

    // Find children of any segment in the chain (excluding continuations)
    const chainIds = new Set(chain.map(s => s.id));
    const childSessions = allSessions.filter(
      s => s.parentIds.some(pid => chainIds.has(pid)) && !s.continuesFrom && !chainIds.has(s.id),
    );

    return {
      originSession: origin,
      segmentIds: chain.map(s => s.id),
      effectiveId: latest.id,
      name: origin.name,
      ...(origin.role ? { role: origin.role } : {}),
      ...(latest.status ? { status: latest.status } : {}),
      isMerge,
      ...(mergeParentNames ? { mergeParentNames } : {}),
      children: collapseCompactionChains(childSessions, allSessions),
    };
  });
}

/**
 * Builds the grouped session graph for the navigator dropdown.
 *
 * Groups sessions by role. Each session appears exactly once.
 * Compaction chains are collapsed into single entries.
 * Sessions within each group are sorted by creation time.
 */
export function buildSessionGraph(sessions: SessionInfo[]): SessionGraphData {
  const normalized = sessions.map(normalizeSession);
  const roots = findRootSessions(normalized);
  const sessionMap = new Map(normalized.map(s => [s.id, s]));

  // Build collapsed entries: one per non-continuation session
  const origins = normalized.filter(s => !s.continuesFrom);
  const processedIds = new Set<string>();

  const collapsed: CollapsedSession[] = origins.map(origin => {
    const chain = getCompactionChain(normalized, origin.id);
    const latest = chain.length > 0 ? chain[chain.length - 1]! : origin;
    const isMerge = chain.some(s => s.parentIds.length > 1);
    chain.forEach(s => processedIds.add(s.id));

    let mergeParentNames: string[] | undefined;
    if (isMerge) {
      const mergeSession = chain.find(s => s.parentIds.length > 1)!;
      mergeParentNames = mergeSession.parentIds.map(pid => {
        const parent = sessionMap.get(pid);
        if (!parent) return pid;
        if (parent.continuesFrom) {
          const originChain = getCompactionChain(normalized, pid);
          return originChain[0]?.name ?? pid;
        }
        return parent.name;
      });
    }

    return {
      originSession: origin,
      segmentIds: chain.map(s => s.id),
      effectiveId: latest.id,
      name: origin.name,
      ...(origin.role ? { role: origin.role } : {}),
      ...(latest.status ? { status: latest.status } : {}),
      isMerge,
      ...(mergeParentNames ? { mergeParentNames } : {}),
      children: [] as CollapsedSession[],
    };
  });

  // Deduplicate: if same session ID appears multiple times, keep first
  const seen = new Set<string>();
  const deduped = collapsed.filter(c => {
    if (seen.has(c.originSession.id)) return false;
    seen.add(c.originSession.id);
    return true;
  });

  // Group by role, sorted by creation time within each group
  const groups: SessionGraphGroup[] = [];

  for (const { role, label } of ROLE_GROUP_ORDER) {
    const matching = deduped.filter(s => (s.role ?? 'unknown') === role);

    if (matching.length > 0) {
      matching.sort((a, b) => {
        const aTime = a.originSession.createdAt ?? '';
        const bTime = b.originSession.createdAt ?? '';
        return aTime.localeCompare(bTime);
      });
      groups.push({ role, label: label(), sessions: matching });
    }
  }

  return {
    groups,
    totalCount: normalized.length,
    rootIds: roots.map(r => r.id),
  };
}

/**
 * Validates the session hierarchy for consistency.
 * Note: Multiple roots are valid (parallel agents).
 */
export function validateSessionHierarchy(sessions: SessionInfo[]): string[] {
  const errors: string[] = [];
  const sessionIds = new Set(sessions.map(s => s.id));

  for (const session of sessions) {
    for (const parentId of session.parentIds) {
      if (!sessionIds.has(parentId)) {
        errors.push(`Session "${session.id}" references non-existent parent "${parentId}"`);
      }
    }

    if (session.continuesFrom && !sessionIds.has(session.continuesFrom)) {
      errors.push(
        `Session "${session.id}" continues from non-existent session "${session.continuesFrom}"`,
      );
    }
  }

  return errors;
}

// =============================================================================
// ViewModel Class
// =============================================================================

export class SessionBreadcrumbsVM {
  private _workspaceName: string;
  private _sessions: SessionInfo[];
  private _currentSessionId: string;
  private _onNavigate: ((sessionId: string) => void) | undefined;
  private _onWorkspaceClick: (() => void) | undefined;

  constructor(config: SessionBreadcrumbsVMConfig) {
    this._workspaceName = config.workspaceName;
    this._sessions = config.sessions.map(normalizeSession);
    this._currentSessionId = config.currentSessionId;
    this._onNavigate = config.onNavigate;
    this._onWorkspaceClick = config.onWorkspaceClick;
  }

  // ---------------------------------------------------------------------------
  // Basic Accessors
  // ---------------------------------------------------------------------------

  get workspaceName(): string {
    return this._workspaceName;
  }

  setWorkspaceName(name: string): void {
    this._workspaceName = name;
  }

  get sessions(): SessionInfo[] {
    return [...this._sessions];
  }

  get sessionCount(): number {
    return this._sessions.length;
  }

  get currentSessionId(): string {
    return this._currentSessionId;
  }

  get currentSession(): SessionInfo | undefined {
    return this._sessions.find(s => s.id === this._currentSessionId);
  }

  // ---------------------------------------------------------------------------
  // Breadcrumb Path
  // ---------------------------------------------------------------------------

  get breadcrumbPath(): BreadcrumbEntry[] {
    const pathIds = buildPathToSession(this._sessions, this._currentSessionId);
    const sessionMap = new Map(this._sessions.map(s => [s.id, s]));
    const current = this.currentSession;

    return pathIds.map(id => {
      const session = sessionMap.get(id);
      if (!session) {
        const name = format(t({ ctx: 'session name' })`Unknown`);
        return { id, name, isActive: id === this._currentSessionId, depth: 0 };
      }

      const entry: BreadcrumbEntry = {
        id: session.id,
        name: session.name,
        isActive:
          session.id === this._currentSessionId ||
          (current?.continuesFrom !== undefined &&
            getCompactionChain(this._sessions, session.id).some(
              s => s.id === this._currentSessionId,
            )),
        depth: session.depth,
      };

      // Add compaction segment info if current session is a compaction continuation
      if (entry.isActive && current) {
        const chain = getCompactionChain(this._sessions, current.id);
        if (chain.length > 1) {
          const idx = chain.findIndex(s => s.id === this._currentSessionId);
          if (idx >= 0) {
            entry.compactionSegment = `${idx + 1}/${chain.length}`;
          }
        }
      }

      return entry;
    });
  }

  get currentDepth(): number {
    return calculateSessionDepth(this._sessions, this._currentSessionId);
  }

  get isSubSession(): boolean {
    return this.currentDepth > 0;
  }

  // ---------------------------------------------------------------------------
  // Session Graph (for navigator dropdown)
  // ---------------------------------------------------------------------------

  get sessionGraph(): SessionGraphData {
    return buildSessionGraph(this._sessions);
  }

  // ---------------------------------------------------------------------------
  // DAG queries
  // ---------------------------------------------------------------------------

  /** Is this session a merge node (multiple parents)? */
  isMergeNode(sessionId: string): boolean {
    const session = this._sessions.find(s => s.id === sessionId);
    return session ? session.parentIds.length > 1 : false;
  }

  /** Is this session a compaction continuation? */
  isCompactionContinuation(sessionId: string): boolean {
    const session = this._sessions.find(s => s.id === sessionId);
    return session?.continuesFrom !== undefined;
  }

  /** Get the compaction chain for a session. */
  getCompactionChain(sessionId: string): SessionInfo[] {
    return getCompactionChain(this._sessions, sessionId);
  }

  /** Get all parent sessions of a merge node. */
  getParentSessions(sessionId: string): SessionInfo[] {
    const session = this._sessions.find(s => s.id === sessionId);
    if (!session) return [];
    return session.parentIds
      .map(pid => this._sessions.find(s => s.id === pid))
      .filter((s): s is SessionInfo => s !== undefined);
  }

  // ---------------------------------------------------------------------------
  // Sibling and Hierarchy Navigation
  // ---------------------------------------------------------------------------

  get siblings(): SessionInfo[] {
    return getSiblings(this._sessions, this._currentSessionId);
  }

  get siblingCount(): number {
    return this.siblings.length;
  }

  get hasMultipleSiblings(): boolean {
    return this.siblingCount > 1;
  }

  get parentSession(): SessionInfo | undefined {
    const current = this.currentSession;
    if (!current) return undefined;
    const primaryParent = getPrimaryParentId(current);
    if (!primaryParent) return undefined;
    return this._sessions.find(s => s.id === primaryParent);
  }

  get childSessions(): SessionInfo[] {
    return getChildren(this._sessions, this._currentSessionId);
  }

  get hasChildSessions(): boolean {
    return this.childSessions.length > 0;
  }

  get rootSessions(): SessionInfo[] {
    return findRootSessions(this._sessions);
  }

  /** @deprecated Use rootSessions */
  get rootSession(): SessionInfo | undefined {
    return this.rootSessions[0];
  }

  // ---------------------------------------------------------------------------
  // Session Management
  // ---------------------------------------------------------------------------

  setCurrentSession(sessionId: string): void {
    if (this._sessions.some(s => s.id === sessionId)) {
      this._currentSessionId = sessionId;
    }
  }

  addSession(session: SessionInfo): void {
    if (!this._sessions.some(s => s.id === session.id)) {
      this._sessions.push(normalizeSession(session));
    }
  }

  createSubSession(parentId: string, branchingPrompt: string, sessionId: string): SessionInfo {
    const parent = this._sessions.find(s => s.id === parentId);
    const parentDepth = parent?.depth ?? 0;

    const newSession: SessionInfo = {
      id: sessionId,
      name: generateSessionNameFromPrompt(branchingPrompt),
      parentIds: [parentId],
      depth: parentDepth + 1,
      branchingPrompt,
      createdAt: new Date().toISOString(),
      hasChildren: false,
    };

    this.addSession(newSession);

    if (parent) {
      parent.hasChildren = true;
    }

    return newSession;
  }

  removeSession(sessionId: string): void {
    const index = this._sessions.findIndex(s => s.id === sessionId);
    if (index >= 0) {
      this._sessions.splice(index, 1);
    }
  }

  updateSession(sessionId: string, updates: Partial<SessionInfo>): void {
    const session = this._sessions.find(s => s.id === sessionId);
    if (session) {
      Object.assign(session, updates);
    }
  }

  setSessions(sessions: SessionInfo[]): void {
    this._sessions = sessions.map(normalizeSession);
  }

  // ---------------------------------------------------------------------------
  // Navigation
  // ---------------------------------------------------------------------------

  navigateToSession(sessionId: string): void {
    this._onNavigate?.(sessionId);
  }

  navigateToWorkspace(): void {
    this._onWorkspaceClick?.();
  }

  navigateToParent(): boolean {
    const parent = this.parentSession;
    if (parent) {
      this.navigateToSession(parent.id);
      return true;
    }
    return false;
  }

  navigateToRoot(): boolean {
    const root = this.rootSessions[0];
    if (root) {
      this.navigateToSession(root.id);
      return true;
    }
    return false;
  }

  // ---------------------------------------------------------------------------
  // Callback Management
  // ---------------------------------------------------------------------------

  setOnNavigate(callback: ((sessionId: string) => void) | undefined): void {
    this._onNavigate = callback;
  }

  setOnWorkspaceClick(callback: (() => void) | undefined): void {
    this._onWorkspaceClick = callback;
  }

  // ---------------------------------------------------------------------------
  // Lookup Methods
  // ---------------------------------------------------------------------------

  getSession(sessionId: string): SessionInfo | undefined {
    return this._sessions.find(s => s.id === sessionId);
  }

  hasSession(sessionId: string): boolean {
    return this._sessions.some(s => s.id === sessionId);
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  validate(): string[] {
    return validateSessionHierarchy(this._sessions);
  }

  get isValid(): boolean {
    return this.validate().length === 0;
  }

  // ---------------------------------------------------------------------------
  // Summary
  // ---------------------------------------------------------------------------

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

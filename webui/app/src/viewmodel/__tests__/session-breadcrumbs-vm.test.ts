/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: Session Breadcrumbs ViewModel Tests
 *
 * Comprehensive test suite for the SessionBreadcrumbsVM covering:
 * - Breadcrumb path generation
 * - Sibling session discovery
 * - Sub-session tree management
 * - Navigation callbacks
 * - Session hierarchy validation
 * - Auto-generated session names
 * - DAG features: compaction chains, merge nodes, multiple roots
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  SessionBreadcrumbsVM,
  type SessionBreadcrumbsVMConfig,
  type SessionInfo,
  // Helper functions
  generateSessionNameFromPrompt,
  buildPathToSession,
  getSiblings,
  getChildren,
  findRootSession,
  findRootSessions,
  calculateSessionDepth,
  hasChildren,
  getDescendants,
  validateSessionHierarchy,
  normalizeSession,
  getPrimaryParentId,
  getCompactionChain,
  collapseCompactionChains,
  buildSessionGraph,
  MAX_SESSION_NAME_LENGTH,
} from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a session hierarchy for testing.
 *
 * Structure:
 * - session-1 (Main, depth 0)
 *   - session-2 (Fix auth, depth 1)
 *     - session-4 (Add validation, depth 2)
 *   - session-3 (Add tests, depth 1)
 */
function createSessionHierarchy(): SessionInfo[] {
  return [
    { id: 'session-1', name: 'Main', parentIds: [], depth: 0, createdAt: '2026-01-01T10:00:00Z' },
    {
      id: 'session-2',
      name: 'Fix auth',
      parentIds: ['session-1'],
      depth: 1,
      createdAt: '2026-01-01T11:00:00Z',
    },
    {
      id: 'session-3',
      name: 'Add tests',
      parentIds: ['session-1'],
      depth: 1,
      createdAt: '2026-01-01T12:00:00Z',
    },
    {
      id: 'session-4',
      name: 'Add validation',
      parentIds: ['session-2'],
      depth: 2,
      createdAt: '2026-01-01T13:00:00Z',
    },
  ];
}

/**
 * Creates a basic config for testing.
 */
function createConfig(overrides?: Partial<SessionBreadcrumbsVMConfig>): SessionBreadcrumbsVMConfig {
  return {
    workspaceName: 'my-project',
    sessions: createSessionHierarchy(),
    currentSessionId: 'session-2',
    onNavigate: vi.fn(),
    onWorkspaceClick: vi.fn(),
    ...overrides,
  };
}

// =============================================================================
// Helper Function Tests
// =============================================================================

describe('SessionBreadcrumbsVM Helper Functions', () => {
  describe('generateSessionNameFromPrompt', () => {
    it('returns "Untitled" for empty prompt', () => {
      expect(generateSessionNameFromPrompt('')).toBe('Untitled');
    });

    it('returns cleaned prompt if within limit', () => {
      expect(generateSessionNameFromPrompt('Fix the bug')).toBe('Fix the bug');
    });

    it('cleans up whitespace and newlines', () => {
      expect(generateSessionNameFromPrompt('Fix\n  the\t\tbug')).toBe('Fix the bug');
    });

    it('truncates at word boundary if possible', () => {
      const longPrompt =
        'This is a very long prompt that exceeds the maximum allowed length for session names';
      const result = generateSessionNameFromPrompt(longPrompt);
      expect(result.length).toBeLessThanOrEqual(MAX_SESSION_NAME_LENGTH + 3); // +3 for ellipsis
      expect(result.endsWith('...')).toBe(true);
    });

    it('truncates without word boundary if no good break point', () => {
      const longWord = 'a'.repeat(50);
      const result = generateSessionNameFromPrompt(longWord);
      expect(result.length).toBe(MAX_SESSION_NAME_LENGTH + 3);
      expect(result.endsWith('...')).toBe(true);
    });
  });

  describe('normalizeSession', () => {
    it('fills parentIds from legacy parentId', () => {
      const session: SessionInfo = {
        id: 's1',
        name: 'Test',
        parentIds: [],
        parentId: 'p1',
        depth: 1,
      };
      const normalized = normalizeSession(session);
      expect(normalized.parentIds).toEqual(['p1']);
    });

    it('keeps empty parentIds when parentId is null', () => {
      const session: SessionInfo = {
        id: 's1',
        name: 'Test',
        parentIds: [],
        parentId: null,
        depth: 0,
      };
      const normalized = normalizeSession(session);
      expect(normalized.parentIds).toEqual([]);
    });

    it('preserves existing parentIds when non-empty', () => {
      const session: SessionInfo = {
        id: 's1',
        name: 'Test',
        parentIds: ['p1', 'p2'],
        depth: 1,
      };
      const normalized = normalizeSession(session);
      expect(normalized.parentIds).toEqual(['p1', 'p2']);
    });
  });

  describe('getPrimaryParentId', () => {
    it('returns first parent ID', () => {
      const session: SessionInfo = { id: 's1', name: 'Test', parentIds: ['p1', 'p2'], depth: 1 };
      expect(getPrimaryParentId(session)).toBe('p1');
    });

    it('returns null for root session', () => {
      const session: SessionInfo = { id: 's1', name: 'Test', parentIds: [], depth: 0 };
      expect(getPrimaryParentId(session)).toBeNull();
    });
  });

  describe('buildPathToSession', () => {
    it('returns single-element path for root session', () => {
      const sessions = createSessionHierarchy();
      const path = buildPathToSession(sessions, 'session-1');
      expect(path).toEqual(['session-1']);
    });

    it('returns correct path for depth 1 session', () => {
      const sessions = createSessionHierarchy();
      const path = buildPathToSession(sessions, 'session-2');
      expect(path).toEqual(['session-1', 'session-2']);
    });

    it('returns correct path for depth 2 session', () => {
      const sessions = createSessionHierarchy();
      const path = buildPathToSession(sessions, 'session-4');
      expect(path).toEqual(['session-1', 'session-2', 'session-4']);
    });

    it('returns empty path for non-existent session', () => {
      const sessions = createSessionHierarchy();
      const path = buildPathToSession(sessions, 'non-existent');
      expect(path).toEqual([]);
    });
  });

  describe('getSiblings', () => {
    it('returns single sibling for root session', () => {
      const sessions = createSessionHierarchy();
      const siblings = getSiblings(sessions, 'session-1');
      expect(siblings.length).toBe(1);
      expect(siblings[0]!.id).toBe('session-1');
    });

    it('returns all siblings including self', () => {
      const sessions = createSessionHierarchy();
      const siblings = getSiblings(sessions, 'session-2');
      expect(siblings.length).toBe(2);
      expect(siblings.map(s => s.id)).toEqual(['session-2', 'session-3']);
    });

    it('returns empty array for non-existent session', () => {
      const sessions = createSessionHierarchy();
      const siblings = getSiblings(sessions, 'non-existent');
      expect(siblings).toEqual([]);
    });

    it('sorts siblings by creation time', () => {
      const sessions = createSessionHierarchy();
      const siblings = getSiblings(sessions, 'session-2');
      expect(siblings[0]!.createdAt! < siblings[1]!.createdAt!).toBe(true);
    });
  });

  describe('getChildren', () => {
    it('returns children of root session', () => {
      const sessions = createSessionHierarchy();
      const children = getChildren(sessions, 'session-1');
      expect(children.length).toBe(2);
      expect(children.map(c => c.id)).toEqual(['session-2', 'session-3']);
    });

    it('returns children of intermediate session', () => {
      const sessions = createSessionHierarchy();
      const children = getChildren(sessions, 'session-2');
      expect(children.length).toBe(1);
      expect(children[0]!.id).toBe('session-4');
    });

    it('returns empty array for leaf session', () => {
      const sessions = createSessionHierarchy();
      const children = getChildren(sessions, 'session-4');
      expect(children).toEqual([]);
    });
  });

  describe('findRootSession', () => {
    it('finds root session with empty parentIds', () => {
      const sessions = createSessionHierarchy();
      const root = findRootSession(sessions);
      expect(root?.id).toBe('session-1');
    });

    it('returns undefined for empty array', () => {
      const root = findRootSession([]);
      expect(root).toBeUndefined();
    });
  });

  describe('findRootSessions', () => {
    it('finds single root', () => {
      const sessions = createSessionHierarchy();
      const roots = findRootSessions(sessions);
      expect(roots.length).toBe(1);
      expect(roots[0]!.id).toBe('session-1');
    });

    it('finds multiple roots (parallel agents)', () => {
      const sessions: SessionInfo[] = [
        { id: 'r1', name: 'Agent A', parentIds: [], depth: 0 },
        { id: 'r2', name: 'Agent B', parentIds: [], depth: 0 },
        { id: 'c1', name: 'Child of A', parentIds: ['r1'], depth: 1 },
      ];
      const roots = findRootSessions(sessions);
      expect(roots.length).toBe(2);
      expect(roots.map(r => r.id).sort()).toEqual(['r1', 'r2']);
    });

    it('excludes compaction continuations from roots', () => {
      const sessions: SessionInfo[] = [
        { id: 's1', name: 'Origin', parentIds: [], depth: 0 },
        { id: 's1b', name: 'Continuation', parentIds: [], continuesFrom: 's1', depth: 0 },
      ];
      const roots = findRootSessions(sessions);
      expect(roots.length).toBe(1);
      expect(roots[0]!.id).toBe('s1');
    });
  });

  describe('calculateSessionDepth', () => {
    it('returns 0 for root session', () => {
      const sessions = createSessionHierarchy();
      expect(calculateSessionDepth(sessions, 'session-1')).toBe(0);
    });

    it('returns 1 for depth 1 session', () => {
      const sessions = createSessionHierarchy();
      expect(calculateSessionDepth(sessions, 'session-2')).toBe(1);
    });

    it('returns 2 for depth 2 session', () => {
      const sessions = createSessionHierarchy();
      expect(calculateSessionDepth(sessions, 'session-4')).toBe(2);
    });

    it('returns 0 for non-existent session', () => {
      const sessions = createSessionHierarchy();
      expect(calculateSessionDepth(sessions, 'non-existent')).toBe(0);
    });
  });

  describe('hasChildren', () => {
    it('returns true for session with children', () => {
      const sessions = createSessionHierarchy();
      expect(hasChildren(sessions, 'session-1')).toBe(true);
      expect(hasChildren(sessions, 'session-2')).toBe(true);
    });

    it('returns false for leaf session', () => {
      const sessions = createSessionHierarchy();
      expect(hasChildren(sessions, 'session-3')).toBe(false);
      expect(hasChildren(sessions, 'session-4')).toBe(false);
    });
  });

  describe('getDescendants', () => {
    it('returns all descendants of root', () => {
      const sessions = createSessionHierarchy();
      const descendants = getDescendants(sessions, 'session-1');
      expect(descendants.length).toBe(3);
      expect(descendants.map(d => d.id).sort()).toEqual(['session-2', 'session-3', 'session-4']);
    });

    it('returns descendants of intermediate session', () => {
      const sessions = createSessionHierarchy();
      const descendants = getDescendants(sessions, 'session-2');
      expect(descendants.length).toBe(1);
      expect(descendants[0]!.id).toBe('session-4');
    });

    it('returns empty array for leaf session', () => {
      const sessions = createSessionHierarchy();
      const descendants = getDescendants(sessions, 'session-4');
      expect(descendants).toEqual([]);
    });
  });

  describe('getCompactionChain', () => {
    it('returns single-element chain for non-compacted session', () => {
      const sessions = createSessionHierarchy();
      const chain = getCompactionChain(sessions, 'session-1');
      expect(chain.length).toBe(1);
      expect(chain[0]!.id).toBe('session-1');
    });

    it('returns full chain for compacted session', () => {
      const sessions: SessionInfo[] = [
        { id: 's1', name: 'Impl', parentIds: [], depth: 0 },
        { id: 's1b', name: 'Impl (cont)', parentIds: [], continuesFrom: 's1', depth: 0 },
        { id: 's1c', name: 'Impl (cont 2)', parentIds: [], continuesFrom: 's1b', depth: 0 },
      ];
      const chain = getCompactionChain(sessions, 's1c');
      expect(chain.map(s => s.id)).toEqual(['s1', 's1b', 's1c']);
    });

    it('returns full chain when starting from origin', () => {
      const sessions: SessionInfo[] = [
        { id: 's1', name: 'Impl', parentIds: [], depth: 0 },
        { id: 's1b', name: 'Impl (cont)', parentIds: [], continuesFrom: 's1', depth: 0 },
      ];
      const chain = getCompactionChain(sessions, 's1');
      expect(chain.map(s => s.id)).toEqual(['s1', 's1b']);
    });

    it('returns full chain when starting from middle', () => {
      const sessions: SessionInfo[] = [
        { id: 's1', name: 'Impl', parentIds: [], depth: 0 },
        { id: 's1b', name: 'Impl (cont)', parentIds: [], continuesFrom: 's1', depth: 0 },
        { id: 's1c', name: 'Impl (cont 2)', parentIds: [], continuesFrom: 's1b', depth: 0 },
      ];
      const chain = getCompactionChain(sessions, 's1b');
      expect(chain.map(s => s.id)).toEqual(['s1', 's1b', 's1c']);
    });
  });

  describe('collapseCompactionChains', () => {
    it('collapses a compaction chain into one entry', () => {
      const sessions: SessionInfo[] = [
        {
          id: 's1',
          name: 'Impl',
          parentIds: [],
          depth: 0,
          role: 'implementation',
          status: 'completed',
        },
        {
          id: 's1b',
          name: 'Impl (cont)',
          parentIds: [],
          continuesFrom: 's1',
          depth: 0,
          role: 'implementation',
          status: 'running',
        },
      ];
      const collapsed = collapseCompactionChains(sessions, sessions);
      expect(collapsed.length).toBe(1);
      expect(collapsed[0]!.originSession.id).toBe('s1');
      expect(collapsed[0]!.segmentIds).toEqual(['s1', 's1b']);
      expect(collapsed[0]!.effectiveId).toBe('s1b');
      expect(collapsed[0]!.status).toBe('running');
    });

    it('marks merge nodes correctly', () => {
      const sessions: SessionInfo[] = [
        { id: 'a', name: 'Impl', parentIds: [], depth: 0, role: 'implementation' },
        { id: 'b', name: 'Review', parentIds: [], depth: 0, role: 'reviewer' },
        { id: 'c', name: 'Supervisor', parentIds: ['a', 'b'], depth: 1, role: 'supervisor' },
      ];
      const collapsed = collapseCompactionChains([sessions[2]!], sessions);
      expect(collapsed.length).toBe(1);
      expect(collapsed[0]!.isMerge).toBe(true);
      expect(collapsed[0]!.mergeParentNames).toEqual(['Impl', 'Review']);
    });
  });

  describe('buildSessionGraph', () => {
    it('groups sessions by role', () => {
      const sessions: SessionInfo[] = [
        { id: 'm1', name: 'Manager', parentIds: [], depth: 0, role: 'manager' },
        { id: 'i1', name: 'Impl 1', parentIds: ['m1'], depth: 1, role: 'implementation' },
        { id: 'i2', name: 'Impl 2', parentIds: ['m1'], depth: 1, role: 'implementation' },
        { id: 'r1', name: 'Review', parentIds: ['i1'], depth: 2, role: 'reviewer' },
      ];
      const graph = buildSessionGraph(sessions);
      expect(graph.totalCount).toBe(4);
      expect(graph.rootIds).toEqual(['m1']);
      expect(graph.groups.length).toBe(3); // manager, implementation, reviewer
      expect(graph.groups.find(g => g.role === 'implementation')!.sessions.length).toBe(2);
    });

    it('handles multiple roots', () => {
      const sessions: SessionInfo[] = [
        { id: 'r1', name: 'Agent A', parentIds: [], depth: 0, role: 'implementation' },
        { id: 'r2', name: 'Agent B', parentIds: [], depth: 0, role: 'implementation' },
      ];
      const graph = buildSessionGraph(sessions);
      expect(graph.rootIds.sort()).toEqual(['r1', 'r2']);
      expect(graph.totalCount).toBe(2);
    });
  });

  describe('validateSessionHierarchy', () => {
    it('returns no errors for valid hierarchy', () => {
      const sessions = createSessionHierarchy();
      const errors = validateSessionHierarchy(sessions);
      expect(errors).toEqual([]);
    });

    it('detects missing parent reference', () => {
      const sessions: SessionInfo[] = [
        { id: 'session-1', name: 'Main', parentIds: [], depth: 0 },
        { id: 'session-2', name: 'Orphan', parentIds: ['non-existent'], depth: 1 },
      ];
      const errors = validateSessionHierarchy(sessions);
      expect(errors.length).toBe(1);
      expect(errors[0]).toContain('non-existent parent');
    });

    it('does not flag multiple roots as an error', () => {
      const sessions: SessionInfo[] = [
        { id: 'r1', name: 'Root A', parentIds: [], depth: 0 },
        { id: 'r2', name: 'Root B', parentIds: [], depth: 0 },
      ];
      const errors = validateSessionHierarchy(sessions);
      expect(errors).toEqual([]);
    });

    it('detects missing continuesFrom reference', () => {
      const sessions: SessionInfo[] = [
        { id: 's1', name: 'Origin', parentIds: [], depth: 0 },
        { id: 's1b', name: 'Cont', parentIds: [], continuesFrom: 'missing', depth: 0 },
      ];
      const errors = validateSessionHierarchy(sessions);
      expect(errors.length).toBe(1);
      expect(errors[0]).toContain('continues from non-existent');
    });
  });
});

// =============================================================================
// ViewModel Tests
// =============================================================================

describe('SessionBreadcrumbsVM', () => {
  describe('Construction', () => {
    it('creates VM with config', () => {
      const config = createConfig();
      const vm = new SessionBreadcrumbsVM(config);

      expect(vm.workspaceName).toBe('my-project');
      expect(vm.currentSessionId).toBe('session-2');
      expect(vm.sessionCount).toBe(4);
    });

    it('handles empty sessions', () => {
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'empty-workspace',
        sessions: [],
        currentSessionId: 'non-existent',
      });

      expect(vm.sessionCount).toBe(0);
      expect(vm.currentSession).toBeUndefined();
    });
  });

  describe('Breadcrumb Path', () => {
    it('returns correct path for depth 1 session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-2' }));
      const path = vm.breadcrumbPath;

      expect(path.length).toBe(2);
      expect(path[0]!.id).toBe('session-1');
      expect(path[0]!.isActive).toBe(false);
      expect(path[1]!.id).toBe('session-2');
      expect(path[1]!.isActive).toBe(true);
    });

    it('returns correct path for depth 2 session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-4' }));
      const path = vm.breadcrumbPath;

      expect(path.length).toBe(3);
      expect(path.map(p => p.id)).toEqual(['session-1', 'session-2', 'session-4']);
    });

    it('returns single-element path for root session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-1' }));
      const path = vm.breadcrumbPath;

      expect(path.length).toBe(1);
      expect(path[0]!.id).toBe('session-1');
      expect(path[0]!.isActive).toBe(true);
    });
  });

  describe('Siblings', () => {
    it('returns siblings for depth 1 session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-2' }));
      const siblings = vm.siblings;

      expect(siblings.length).toBe(2);
      expect(siblings.map(s => s.id)).toEqual(['session-2', 'session-3']);
    });

    it('returns single sibling for root session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-1' }));
      const siblings = vm.siblings;

      expect(siblings.length).toBe(1);
      expect(siblings[0]!.id).toBe('session-1');
    });

    it('hasMultipleSiblings returns true when siblings > 1', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-2' }));
      expect(vm.hasMultipleSiblings).toBe(true);
    });

    it('hasMultipleSiblings returns false when single sibling', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-1' }));
      expect(vm.hasMultipleSiblings).toBe(false);
    });
  });

  describe('Parent and Children', () => {
    it('returns parent session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-2' }));
      expect(vm.parentSession?.id).toBe('session-1');
    });

    it('returns undefined parent for root session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-1' }));
      expect(vm.parentSession).toBeUndefined();
    });

    it('returns child sessions', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-1' }));
      const children = vm.childSessions;

      expect(children.length).toBe(2);
      expect(children.map(c => c.id)).toEqual(['session-2', 'session-3']);
    });

    it('hasChildSessions returns correct value', () => {
      const vmWithChildren = new SessionBreadcrumbsVM(
        createConfig({ currentSessionId: 'session-1' }),
      );
      expect(vmWithChildren.hasChildSessions).toBe(true);

      const vmWithoutChildren = new SessionBreadcrumbsVM(
        createConfig({ currentSessionId: 'session-4' }),
      );
      expect(vmWithoutChildren.hasChildSessions).toBe(false);
    });
  });

  describe('Depth', () => {
    it('returns correct depth for different sessions', () => {
      const vm1 = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-1' }));
      expect(vm1.currentDepth).toBe(0);
      expect(vm1.isSubSession).toBe(false);

      const vm2 = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-2' }));
      expect(vm2.currentDepth).toBe(1);
      expect(vm2.isSubSession).toBe(true);

      const vm4 = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-4' }));
      expect(vm4.currentDepth).toBe(2);
      expect(vm4.isSubSession).toBe(true);
    });
  });

  describe('Session Management', () => {
    it('setCurrentSession changes current session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      expect(vm.currentSessionId).toBe('session-2');

      vm.setCurrentSession('session-3');
      expect(vm.currentSessionId).toBe('session-3');
    });

    it('setCurrentSession does not change for non-existent session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      vm.setCurrentSession('non-existent');
      expect(vm.currentSessionId).toBe('session-2');
    });

    it('addSession adds new session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      const initialCount = vm.sessionCount;

      vm.addSession({
        id: 'session-5',
        name: 'New session',
        parentIds: ['session-1'],
        depth: 1,
      });

      expect(vm.sessionCount).toBe(initialCount + 1);
      expect(vm.hasSession('session-5')).toBe(true);
    });

    it('addSession does not add duplicate session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      const initialCount = vm.sessionCount;

      vm.addSession({
        id: 'session-1',
        name: 'Duplicate',
        parentIds: [],
        depth: 0,
      });

      expect(vm.sessionCount).toBe(initialCount);
    });

    it('createSubSession creates new sub-session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      const subSession = vm.createSubSession(
        'session-1',
        'Fix the authentication bug',
        'session-5',
      );

      expect(subSession).toBeDefined();
      expect(subSession!.id).toBe('session-5');
      expect(subSession!.parentIds).toEqual(['session-1']);
      expect(subSession!.depth).toBe(1);
      expect(subSession!.name).toBe('Fix the authentication bug');
    });

    it('createSubSession generates name from long prompt', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      const longPrompt =
        'This is a very long prompt that exceeds the maximum allowed length for session names and should be truncated';
      const subSession = vm.createSubSession('session-1', longPrompt, 'session-5');

      expect(subSession!.name.length).toBeLessThanOrEqual(MAX_SESSION_NAME_LENGTH + 3);
      expect(subSession!.name.endsWith('...')).toBe(true);
    });

    it('removeSession removes session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      vm.removeSession('session-4');

      expect(vm.hasSession('session-4')).toBe(false);
    });

    it('updateSession updates session info', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      vm.updateSession('session-2', { name: 'Updated name' });

      const session = vm.getSession('session-2');
      expect(session?.name).toBe('Updated name');
    });
  });

  describe('Navigation', () => {
    it('navigateToSession calls callback', () => {
      const onNavigate = vi.fn();
      const vm = new SessionBreadcrumbsVM(createConfig({ onNavigate }));

      vm.navigateToSession('session-3');
      expect(onNavigate).toHaveBeenCalledWith('session-3');
    });

    it('navigateToWorkspace calls callback', () => {
      const onWorkspaceClick = vi.fn();
      const vm = new SessionBreadcrumbsVM(createConfig({ onWorkspaceClick }));

      vm.navigateToWorkspace();
      expect(onWorkspaceClick).toHaveBeenCalled();
    });

    it('navigateToParent navigates to parent session', () => {
      const onNavigate = vi.fn();
      const vm = new SessionBreadcrumbsVM(
        createConfig({ onNavigate, currentSessionId: 'session-2' }),
      );

      const result = vm.navigateToParent();
      expect(result).toBe(true);
      expect(onNavigate).toHaveBeenCalledWith('session-1');
    });

    it('navigateToParent returns false for root session', () => {
      const onNavigate = vi.fn();
      const vm = new SessionBreadcrumbsVM(
        createConfig({ onNavigate, currentSessionId: 'session-1' }),
      );

      const result = vm.navigateToParent();
      expect(result).toBe(false);
      expect(onNavigate).not.toHaveBeenCalled();
    });

    it('navigateToRoot navigates to root session', () => {
      const onNavigate = vi.fn();
      const vm = new SessionBreadcrumbsVM(
        createConfig({ onNavigate, currentSessionId: 'session-4' }),
      );

      const result = vm.navigateToRoot();
      expect(result).toBe(true);
      expect(onNavigate).toHaveBeenCalledWith('session-1');
    });
  });

  describe('Validation', () => {
    it('isValid returns true for valid hierarchy', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      expect(vm.isValid).toBe(true);
      expect(vm.validate()).toEqual([]);
    });

    it('validate detects errors', () => {
      const sessions: SessionInfo[] = [
        { id: 'session-1', name: 'Main', parentIds: [], depth: 0 },
        { id: 'session-2', name: 'Orphan', parentIds: ['non-existent'], depth: 1 },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 'session-1',
      });

      expect(vm.isValid).toBe(false);
      expect(vm.validate().length).toBeGreaterThan(0);
    });
  });

  describe('Summary', () => {
    it('returns meaningful summary', () => {
      const vm = new SessionBreadcrumbsVM(createConfig({ currentSessionId: 'session-2' }));
      const summary = vm.summary;

      expect(summary).toContain('my-project');
      expect(summary).toContain('session-2');
      expect(summary).toContain('Depth: 1');
      expect(summary).toContain('Siblings: 2');
    });
  });

  describe('Root Session', () => {
    it('rootSession returns the root session', () => {
      const vm = new SessionBreadcrumbsVM(createConfig());
      expect(vm.rootSession?.id).toBe('session-1');
    });

    it('rootSessions returns all root sessions', () => {
      const sessions: SessionInfo[] = [
        { id: 'r1', name: 'Root A', parentIds: [], depth: 0 },
        { id: 'r2', name: 'Root B', parentIds: [], depth: 0 },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 'r1',
      });
      expect(vm.rootSessions.length).toBe(2);
    });
  });

  describe('DAG Queries', () => {
    it('isMergeNode detects merge nodes', () => {
      const sessions: SessionInfo[] = [
        { id: 'a', name: 'Impl', parentIds: [], depth: 0 },
        { id: 'b', name: 'Review', parentIds: [], depth: 0 },
        { id: 'c', name: 'Supervisor', parentIds: ['a', 'b'], depth: 1 },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 'c',
      });

      expect(vm.isMergeNode('c')).toBe(true);
      expect(vm.isMergeNode('a')).toBe(false);
    });

    it('isCompactionContinuation detects continuations', () => {
      const sessions: SessionInfo[] = [
        { id: 's1', name: 'Impl', parentIds: [], depth: 0 },
        { id: 's1b', name: 'Impl (cont)', parentIds: [], continuesFrom: 's1', depth: 0 },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 's1b',
      });

      expect(vm.isCompactionContinuation('s1b')).toBe(true);
      expect(vm.isCompactionContinuation('s1')).toBe(false);
    });

    it('getParentSessions returns all parents of a merge node', () => {
      const sessions: SessionInfo[] = [
        { id: 'a', name: 'Impl', parentIds: [], depth: 0 },
        { id: 'b', name: 'Review', parentIds: [], depth: 0 },
        { id: 'c', name: 'Supervisor', parentIds: ['a', 'b'], depth: 1 },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 'c',
      });

      const parents = vm.getParentSessions('c');
      expect(parents.length).toBe(2);
      expect(parents.map(p => p.id).sort()).toEqual(['a', 'b']);
    });

    it('breadcrumbPath follows primary parent for merge nodes', () => {
      const sessions: SessionInfo[] = [
        { id: 'a', name: 'Impl', parentIds: [], depth: 0 },
        { id: 'b', name: 'Review', parentIds: [], depth: 0 },
        { id: 'c', name: 'Supervisor', parentIds: ['a', 'b'], depth: 1 },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 'c',
      });

      const path = vm.breadcrumbPath;
      // Should follow primary parent 'a', not 'b'
      expect(path.map(p => p.id)).toEqual(['a', 'c']);
    });

    it('sessionGraph groups by role', () => {
      const sessions: SessionInfo[] = [
        { id: 'm1', name: 'Manager', parentIds: [], depth: 0, role: 'manager' },
        { id: 'i1', name: 'Impl', parentIds: ['m1'], depth: 1, role: 'implementation' },
        { id: 'r1', name: 'Review', parentIds: ['i1'], depth: 2, role: 'reviewer' },
      ];
      const vm = new SessionBreadcrumbsVM({
        workspaceName: 'test',
        sessions,
        currentSessionId: 'i1',
      });

      const graph = vm.sessionGraph;
      expect(graph.totalCount).toBe(3);
      expect(graph.groups.length).toBe(3);
    });
  });
});

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: SessionBreadcrumbs Component Tests
 *
 * Comprehensive test suite for the SessionBreadcrumbs component covering:
 * - Workspace link rendering
 * - Session path breadcrumbs
 * - Legacy sibling session dropdown
 * - Session navigator (DAG graph dropdown)
 * - Navigation callbacks
 * - Visual indicators (depth, session count badge)
 * - Accessibility attributes
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent, within } from '@solidjs/testing-library';

import { SessionBreadcrumbs } from '@agent-harbor/webui-shared/components/task-details/SessionBreadcrumbs';

describe('M0.6: SessionBreadcrumbs Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders breadcrumbs navigation', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const nav = screen.getByTestId('session-breadcrumbs');
      expect(nav).toBeTruthy();
    });

    it('renders workspace link', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const workspaceLink = screen.getByTestId('workspace-link');
      expect(workspaceLink).toBeTruthy();
      expect(workspaceLink.textContent).toContain('My Workspace');
    });

    it('renders session path items', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Planning', isActive: false },
            { id: 'session-2', name: 'Implementation', isActive: true },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      // Non-last items get breadcrumb-{id}, last item gets breadcrumb-dropdown-{id}
      const session1 = screen.getByTestId('breadcrumb-session-1');
      const session2 = screen.getByTestId('breadcrumb-dropdown-session-2');

      expect(session1).toBeTruthy();
      expect(session1.textContent).toContain('Planning');

      expect(session2).toBeTruthy();
      expect(session2.textContent).toContain('Implementation');
    });

    it('constrains the current session dropdown inside compact task toolbars', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="agent-harbor"
          sessionPath={[
            {
              id: 'vm-session-ah-agent-long-id',
              name: 'ah review security-lifecycle reviewer',
              isActive: true,
            },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdown = screen.getByTestId('breadcrumb-dropdown-vm-session-ah-agent-long-id');
      const nav = screen.getByTestId('session-breadcrumbs');
      // Clipped sideways only, so the crumbs' menus (share, editor, priority) open below it.
      expect(nav.className).toContain('overflow-x-clip');
      expect(dropdown.className).toContain('min-w-0');
      // Up to 40rem (operator, 2026-11-19), and it shrinks when the bar is short of room.
      expect(dropdown.className).toContain('sm:max-w-[40rem]');
      expect(dropdown.parentElement!.className).toContain('sm:flex-initial');
      expect(dropdown.getAttribute('title')).toBe('Sessions of this task');
      expect(dropdown.getAttribute('aria-label')).toBe(
        'ah review security-lifecycle reviewer: sessions of this task',
      );
      const label = dropdown.querySelector('span');
      expect(label?.className).toContain('flex-1');
      expect(label?.className).toContain('truncate');
    });
  });

  describe('Workspace Navigation', () => {
    it('calls onWorkspaceClick when workspace link clicked', async () => {
      const onWorkspaceClick = vi.fn();

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={onWorkspaceClick}
        />
      ));

      const workspaceLink = screen.getByTestId('workspace-link');
      await fireEvent.click(workspaceLink);

      expect(onWorkspaceClick).toHaveBeenCalledTimes(1);
    });
  });

  describe('Session Navigation', () => {
    it('calls onNavigate when session breadcrumb clicked', async () => {
      const onNavigate = vi.fn();

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Planning', isActive: false },
            { id: 'session-2', name: 'Implementation', isActive: true },
          ]}
          onNavigate={onNavigate}
          onWorkspaceClick={() => {}}
        />
      ));

      const session1 = screen.getByTestId('breadcrumb-session-1');
      await fireEvent.click(session1);

      expect(onNavigate).toHaveBeenCalledWith('session-1');
    });

    it('applies active styling to current session', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Planning', isActive: false },
            { id: 'session-2', name: 'Implementation', isActive: true },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      // Last (active) item uses breadcrumb-dropdown test ID; it is the page's
      // title in the one title-slot style (heading colour, not a brand link).
      const session2 = screen.getByTestId('breadcrumb-dropdown-session-2');
      expect(session2.className).toContain('text-heading');
      expect(session2.className).toContain('font-semibold');
    });

    it('does not apply active styling to inactive sessions', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Planning', isActive: false },
            { id: 'session-2', name: 'Implementation', isActive: true },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const session1 = screen.getByTestId('breadcrumb-session-1');
      expect(session1.classList.contains('text-cyan-400')).toBe(false);
    });
  });

  describe('SessionGraph Dropdown', () => {
    const makeSessions = () => [
      {
        id: 'session-1',
        name: 'Manager',
        parentIds: [] as string[],
        depth: 0,
        role: 'manager' as const,
        status: 'completed',
      },
      {
        id: 'session-2',
        name: 'Implementation',
        parentIds: ['session-1'],
        depth: 1,
        role: 'implementation' as const,
        status: 'running',
      },
    ];

    it('shows dropdown button when sessions exist', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          sessions={makeSessions()}
          currentSessionId="session-2"
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      expect(dropdownButton).toBeTruthy();
    });

    it('opens SessionGraph when button clicked', async () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          sessions={makeSessions()}
          currentSessionId="session-2"
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      const graph = screen.getByTestId('session-graph');
      expect(graph).toBeTruthy();
    });

    it('shows session nodes in graph', async () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          sessions={makeSessions()}
          currentSessionId="session-2"
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      expect(screen.getByTestId('graph-node-session-1')).toBeTruthy();
      expect(screen.getByTestId('graph-node-session-2')).toBeTruthy();
    });

    it('calls onNavigate when session clicked in graph', async () => {
      const onNavigate = vi.fn();

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          sessions={makeSessions()}
          currentSessionId="session-2"
          onNavigate={onNavigate}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      const node = screen.getByTestId('graph-node-session-1');
      await fireEvent.click(node);

      expect(onNavigate).toHaveBeenCalledWith('session-1');
    });

    it('always renders dropdown trigger for the last session path item', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      expect(dropdownButton).toBeTruthy();
    });
  });

  describe('Visual Indicators', () => {
    it('shows depth indicator for multi-level paths', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Parent', isActive: false },
            { id: 'session-2', name: 'Child', isActive: true },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const depthIndicator = screen.getByTestId('depth-indicator');
      expect(depthIndicator).toBeTruthy();
      expect(depthIndicator.textContent).toBe('L2');
    });

    it('does not show depth indicator for single-level paths', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const depthIndicator = screen.queryByTestId('depth-indicator');
      expect(depthIndicator).toBeFalsy();
    });

    it('shows session count badge when sessionGraph has multiple sessions', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          sessionGraph={{
            groups: [
              {
                role: 'implementation',
                label: 'Implementation',
                sessions: [
                  {
                    originSession: {
                      id: 'session-1',
                      name: 'Session 1',
                      parentIds: [],
                      depth: 0,
                      role: 'implementation',
                    },
                    segmentIds: ['session-1'],
                    effectiveId: 'session-1',
                    name: 'Session 1',
                    role: 'implementation',
                    isMerge: false,
                    children: [],
                  },
                  {
                    originSession: {
                      id: 'session-2',
                      name: 'Session 2',
                      parentIds: [],
                      depth: 0,
                      role: 'implementation',
                    },
                    segmentIds: ['session-2'],
                    effectiveId: 'session-2',
                    name: 'Session 2',
                    role: 'implementation',
                    isMerge: false,
                    children: [],
                  },
                  {
                    originSession: {
                      id: 'session-3',
                      name: 'Session 3',
                      parentIds: [],
                      depth: 0,
                      role: 'implementation',
                    },
                    segmentIds: ['session-3'],
                    effectiveId: 'session-3',
                    name: 'Session 3',
                    role: 'implementation',
                    isMerge: false,
                    children: [],
                  },
                ],
              },
            ],
            totalCount: 3,
            rootIds: ['session-1', 'session-2', 'session-3'],
          }}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const badge = screen.getByTestId('session-count-badge');
      expect(badge).toBeTruthy();
      expect(badge.textContent).toContain('3');
    });

    it('does not show session count badge when only one session', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          sessionGraph={{
            groups: [
              {
                role: 'implementation',
                label: 'Implementation',
                sessions: [
                  {
                    originSession: {
                      id: 'session-1',
                      name: 'Session 1',
                      parentIds: [],
                      depth: 0,
                      role: 'implementation',
                    },
                    segmentIds: ['session-1'],
                    effectiveId: 'session-1',
                    name: 'Session 1',
                    role: 'implementation',
                    isMerge: false,
                    children: [],
                  },
                ],
              },
            ],
            totalCount: 1,
            rootIds: ['session-1'],
          }}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const badge = screen.queryByTestId('session-count-badge');
      expect(badge).toBeFalsy();
    });

    it('does not show session count badge when no sessionGraph', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const badge = screen.queryByTestId('session-count-badge');
      expect(badge).toBeFalsy();
    });
  });

  describe('Session Navigator with SessionGraph', () => {
    it('opens session-navigator container when sessions provided', async () => {
      const sessions = [
        {
          id: 'm1',
          name: 'Manager',
          parentIds: [] as string[],
          depth: 0,
          role: 'manager' as const,
          status: 'completed',
        },
        {
          id: 'i1',
          name: 'Impl',
          parentIds: ['m1'],
          depth: 1,
          role: 'implementation' as const,
          status: 'running',
        },
      ];

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'm1', name: 'Manager', isActive: false },
            { id: 'i1', name: 'Impl', isActive: true },
          ]}
          sessions={sessions}
          currentSessionId="i1"
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-i1');
      await fireEvent.click(dropdownButton);

      const navigator = screen.getByTestId('session-navigator');
      expect(navigator).toBeTruthy();
      expect(screen.getByTestId('session-graph')).toBeTruthy();
    });

    it('shows session nodes in the graph', async () => {
      const sessions = [
        {
          id: 'm1',
          name: 'Manager',
          parentIds: [] as string[],
          depth: 0,
          role: 'manager' as const,
          status: 'completed',
        },
        {
          id: 'i1',
          name: 'Impl',
          parentIds: ['m1'],
          depth: 1,
          role: 'implementation' as const,
          status: 'running',
        },
      ];

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'm1', name: 'Manager', isActive: false },
            { id: 'i1', name: 'Impl', isActive: true },
          ]}
          sessions={sessions}
          currentSessionId="i1"
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-i1');
      await fireEvent.click(dropdownButton);

      expect(screen.getByTestId('graph-node-m1')).toBeTruthy();
      expect(screen.getByTestId('graph-node-i1')).toBeTruthy();
    });

    it('navigates when session node clicked in graph', async () => {
      const onNavigate = vi.fn();
      const sessions = [
        {
          id: 'm1',
          name: 'Manager',
          parentIds: [] as string[],
          depth: 0,
          role: 'manager' as const,
          status: 'completed',
        },
        {
          id: 'i1',
          name: 'Impl',
          parentIds: ['m1'],
          depth: 1,
          role: 'implementation' as const,
          status: 'running',
        },
      ];

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'm1', name: 'Manager', isActive: false },
            { id: 'i1', name: 'Impl', isActive: true },
          ]}
          sessions={sessions}
          currentSessionId="i1"
          onNavigate={onNavigate}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-i1');
      await fireEvent.click(dropdownButton);

      const managerEntry = screen.getByTestId('graph-node-m1');
      await fireEvent.click(managerEntry);

      expect(onNavigate).toHaveBeenCalledWith('m1');
    });
  });

  describe('Deep Session Paths', () => {
    it('renders all levels of deep paths', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Level 1', isActive: false },
            { id: 'session-2', name: 'Level 2', isActive: false },
            { id: 'session-3', name: 'Level 3', isActive: true },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      // Non-last items get breadcrumb-{id}, last gets breadcrumb-dropdown-{id}
      expect(screen.getByTestId('breadcrumb-session-1')).toBeTruthy();
      expect(screen.getByTestId('breadcrumb-session-2')).toBeTruthy();
      expect(screen.getByTestId('breadcrumb-dropdown-session-3')).toBeTruthy();
    });

    it('shows correct depth for deep paths', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[
            { id: 'session-1', name: 'Level 1', isActive: false },
            { id: 'session-2', name: 'Level 2', isActive: false },
            { id: 'session-3', name: 'Level 3', isActive: false },
            { id: 'session-4', name: 'Level 4', isActive: true },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const depthIndicator = screen.getByTestId('depth-indicator');
      expect(depthIndicator.textContent).toBe('L4');
    });
  });

  describe('Accessibility', () => {
    it('has proper nav role and aria-label', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const nav = screen.getByTestId('session-breadcrumbs');
      expect(nav.tagName).toBe('NAV');
      expect(nav.getAttribute('aria-label')).toBe('Session navigation');
    });

    it('workspace link has proper aria-label', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const workspaceLink = screen.getByTestId('workspace-link');
      expect(workspaceLink.getAttribute('aria-label')).toBe('Go to workspace');
    });

    it('dropdown button has aria-expanded attribute', async () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      expect(dropdownButton.getAttribute('aria-expanded')).toBe('false');

      await fireEvent.click(dropdownButton);
      expect(dropdownButton.getAttribute('aria-expanded')).toBe('true');
    });

    it('dropdown button has aria-haspopup attribute', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      expect(dropdownButton.getAttribute('aria-haspopup')).toBe('true');
    });
  });

  describe('Event Propagation', () => {
    it('stops propagation on workspace click', async () => {
      const onParentClick = vi.fn();

      render(() => (
        <div onClick={onParentClick}>
          <SessionBreadcrumbs
            workspaceName="My Workspace"
            sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
            onNavigate={() => {}}
            onWorkspaceClick={() => {}}
          />
        </div>
      ));

      const workspaceLink = screen.getByTestId('workspace-link');
      await fireEvent.click(workspaceLink);

      expect(onParentClick).toHaveBeenCalledTimes(0);
    });

    it('stops propagation on session click', async () => {
      const onParentClick = vi.fn();

      render(() => (
        <div onClick={onParentClick}>
          <SessionBreadcrumbs
            workspaceName="My Workspace"
            sessionPath={[
              { id: 'session-1', name: 'Session 1', isActive: false },
              { id: 'session-2', name: 'Session 2', isActive: true },
            ]}
            onNavigate={() => {}}
            onWorkspaceClick={() => {}}
          />
        </div>
      ));

      const session1 = screen.getByTestId('breadcrumb-session-1');
      await fireEvent.click(session1);

      expect(onParentClick).toHaveBeenCalledTimes(0);
    });
  });

  describe('Empty States', () => {
    it('handles empty session path', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const nav = screen.getByTestId('session-breadcrumbs');
      expect(nav).toBeTruthy();

      // Should still render workspace link
      const workspaceLink = screen.getByTestId('workspace-link');
      expect(workspaceLink).toBeTruthy();
    });

    it('handles empty siblings array', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      // Should not crash and should render normally
      const nav = screen.getByTestId('session-breadcrumbs');
      expect(nav).toBeTruthy();
    });
  });

  // ---------------------------------------------------------------------------
  // Live agents row + Manager chevron + popup
  // ---------------------------------------------------------------------------

  describe('Live Agents Row & Manager Popup', () => {
    const baseAgents = [
      { id: 'mgr-1', role: 'manager' as const, label: 'Manager', status: 'running' as const },
      { id: 'rev-sec', role: 'reviewer' as const, label: 'Security', status: 'running' as const },
      { id: 'rev-test', role: 'reviewer' as const, label: 'Tests', status: 'running' as const },
    ];

    it('does not render the agents row when activeAgents is omitted', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      expect(screen.queryByTestId('active-agents-row')).toBeNull();
      expect(screen.queryByTestId('manager-chevron-button')).toBeNull();
    });

    it('renders an avatar for each active agent and the manager chevron', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      expect(screen.getByTestId('active-agents-row')).toBeTruthy();
      expect(screen.getByTestId('agent-avatar-mgr-1')).toBeTruthy();
      expect(screen.getByTestId('agent-avatar-rev-sec')).toBeTruthy();
      expect(screen.getByTestId('agent-avatar-rev-test')).toBeTruthy();
      expect(screen.getByTestId('manager-chevron-button')).toBeTruthy();
    });

    it('does not render the chevron when no manager session is active', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents.filter(a => a.role !== 'manager')}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      expect(screen.queryByTestId('manager-chevron-button')).toBeNull();
      expect(screen.queryByTestId('manager-chevron-group')).toBeNull();
    });

    it('fires onFocusAgent when a leaf avatar is clicked', async () => {
      const onFocusAgent = vi.fn();
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          onFocusAgent={onFocusAgent}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      await fireEvent.click(screen.getByTestId('agent-avatar-rev-sec'));
      expect(onFocusAgent).toHaveBeenCalledWith('rev-sec');
    });

    it('fires onToggleManagerPopup when the chevron is clicked', async () => {
      const onToggle = vi.fn();
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          onToggleManagerPopup={onToggle}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      await fireEvent.click(screen.getByTestId('manager-chevron-button'));
      expect(onToggle).toHaveBeenCalledTimes(1);
    });

    it('renders the popup body only when isManagerPopupOpen is true', () => {
      const { unmount } = render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          isManagerPopupOpen={false}
          renderManagerPopup={() => <div data-testid="popup-body">hi</div>}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      expect(screen.queryByTestId('manager-popover')).toBeNull();
      expect(screen.queryByTestId('popup-body')).toBeNull();
      unmount();

      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          isManagerPopupOpen={true}
          renderManagerPopup={() => <div data-testid="popup-body">hi</div>}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      expect(screen.getByTestId('manager-popover')).toBeTruthy();
      expect(screen.getByTestId('popup-body')).toBeTruthy();
    });

    it('is as small as the crumb icons: 24 px tall, 16 px avatars, a named group', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      const pill = screen.getByTestId('active-agents-row');
      expect(pill.className.split(/\s+/)).toContain('h-6');
      expect(pill.getAttribute('role')).toBe('group');
      expect(pill.getAttribute('aria-label')).toBe('3 live agents: Manager, Reviewer, Reviewer');
      expect(pill.getAttribute('title')).toBe(pill.getAttribute('aria-label'));
      for (const id of ['mgr-1', 'rev-sec', 'rev-test']) {
        const avatar = screen.getByTestId(`agent-avatar-${id}`);
        // A capsule at least 20 px wide: a glyph like MG widens it (TDP-AREQ26).
        expect(avatar.style.minWidth).toBe('20px');
        expect(avatar.style.width).toBe('');
        expect(avatar.style.height).toBe('20px');
        // No double outline: no border, no offset ring.
        expect(avatar.style.border).toBe('');
        expect(avatar.className).not.toContain('ring-offset');
      }
      // Liveness is a small dot, not a ring.
      expect(
        within(screen.getByTestId('agent-avatar-rev-sec')).getByTestId('agent-avatar-status').style
          .width,
      ).toBe('6px');
      expect(pill.textContent).not.toContain('live');
    });

    it('shows three avatars, then "+N" that shows the rest; a hidden agent stays focusable', async () => {
      const onFocusAgent = vi.fn();
      const many = [
        ...baseAgents,
        { id: 'rev-perf', role: 'reviewer' as const, label: 'Perf', status: 'running' as const },
        { id: 'res-1', role: 'research' as const, label: 'Research', status: 'running' as const },
        { id: 'plan-1', role: 'planning' as const, label: 'Plan', status: 'running' as const },
      ];
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={many}
          onFocusAgent={onFocusAgent}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      expect(screen.getByTestId('active-agents-row').getAttribute('aria-label')).toMatch(
        /^6 live agents: /,
      );
      // Five leaf agents: three shown, "+2", and the Manager.
      expect(screen.getByTestId('agent-avatar-rev-sec')).toBeTruthy();
      expect(screen.getByTestId('agent-avatar-rev-perf')).toBeTruthy();
      expect(screen.queryByTestId('agent-avatar-res-1')).toBeNull();
      expect(screen.queryByTestId('agent-avatar-plan-1')).toBeNull();
      expect(screen.getByTestId('agent-avatar-mgr-1')).toBeTruthy();
      const more = screen.getByTestId('active-agents-more');
      expect(more.textContent).toBe('+2');
      await fireEvent.click(more);
      expect(more.getAttribute('aria-expanded')).toBe('true');
      await fireEvent.click(screen.getByTestId('agent-avatar-plan-1'));
      expect(onFocusAgent).toHaveBeenCalledWith('plan-1');
    });

    it('marks the focused leaf avatar as selected via data attribute', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="WS"
          sessionPath={[{ id: 's1', name: 'S1', isActive: true }]}
          activeAgents={baseAgents}
          focusedAgentId="rev-test"
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));
      const selected = screen.getByTestId('agent-avatar-rev-test');
      expect(selected.getAttribute('data-selected')).toBe('true');
      const unselected = screen.getByTestId('agent-avatar-rev-sec');
      expect(unselected.getAttribute('data-selected')).toBe('false');
    });
  });

  // TDP-AREQ2 (specs/WebUI-Task-Details-Page.md): the task page has one
  // breadcrumb and no separate workspace crumb; the hamburger menu's Dashboard
  // entry is the way back. Omitting the workspace removes its link and the
  // separator that would lead the task title.
  describe('without a workspace crumb (TDP-AREQ2)', () => {
    it('tdp_areq2_no_workspace_link_and_no_leading_separator_when_the_workspace_is_omitted', () => {
      render(() => (
        <SessionBreadcrumbs
          sessionPath={[{ id: 's1', name: 'Fix the login bug', isActive: true }]}
          onNavigate={() => {}}
        />
      ));
      expect(screen.queryByTestId('workspace-link')).toBeNull();
      const nav = screen.getByTestId('session-breadcrumbs');
      // The task title is the first thing in the trail: nothing precedes it.
      expect(
        nav.firstElementChild?.querySelector('[data-testid="breadcrumb-dropdown-s1"]'),
      ).not.toBeNull();
      expect(nav.textContent).toContain('Fix the login bug');
    });

    it('tdp_areq2_a_deeper_path_keeps_its_separators_between_sessions', () => {
      render(() => (
        <SessionBreadcrumbs
          sessionPath={[
            { id: 'root', name: 'Manager', isActive: false },
            { id: 'leaf', name: 'Implementation', isActive: true },
          ]}
          onNavigate={() => {}}
        />
      ));
      expect(screen.queryByTestId('workspace-link')).toBeNull();
      expect(screen.getByTestId('breadcrumb-root')).toBeTruthy();
      expect(screen.getByTestId('breadcrumb-dropdown-leaf')).toBeTruthy();
      expect(screen.getAllByTestId('breadcrumb-separator')).toHaveLength(1);
    });
  });
});

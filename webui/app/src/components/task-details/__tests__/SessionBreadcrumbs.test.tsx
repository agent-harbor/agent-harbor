/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: SessionBreadcrumbs Component Tests
 *
 * Comprehensive test suite for the SessionBreadcrumbs component covering:
 * - Workspace link rendering
 * - Session path breadcrumbs
 * - Sibling session dropdown
 * - Navigation callbacks
 * - Visual indicators (depth, fork count)
 * - Accessibility attributes
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { SessionBreadcrumbs } from '../SessionBreadcrumbs';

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

      const session1 = screen.getByTestId('breadcrumb-session-1');
      const session2 = screen.getByTestId('breadcrumb-session-2');

      expect(session1).toBeTruthy();
      expect(session1.textContent).toContain('Planning');

      expect(session2).toBeTruthy();
      expect(session2.textContent).toContain('Implementation');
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

      const session2 = screen.getByTestId('breadcrumb-session-2');
      expect(session2.classList.contains('text-brand-primary')).toBe(true);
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

  describe('Siblings Dropdown', () => {
    it('shows dropdown button when siblings exist', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      expect(dropdownButton).toBeTruthy();
    });

    it('opens dropdown when button clicked', async () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      const dropdown = screen.getByTestId('siblings-dropdown');
      expect(dropdown).toBeTruthy();
    });

    it('shows all siblings in dropdown', async () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
            { id: 'session-3', name: 'Session 3' },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      const sibling1 = screen.getByTestId('sibling-session-1');
      const sibling2 = screen.getByTestId('sibling-session-2');
      const sibling3 = screen.getByTestId('sibling-session-3');

      expect(sibling1).toBeTruthy();
      expect(sibling2).toBeTruthy();
      expect(sibling3).toBeTruthy();
    });

    it('calls onNavigate when sibling selected', async () => {
      const onNavigate = vi.fn();

      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
          ]}
          onNavigate={onNavigate}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      const sibling2 = screen.getByTestId('sibling-session-2');
      await fireEvent.click(sibling2);

      expect(onNavigate).toHaveBeenCalledWith('session-2');
    });

    it('highlights current session in dropdown', async () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.getByTestId('breadcrumb-dropdown-session-1');
      await fireEvent.click(dropdownButton);

      const sibling1 = screen.getByTestId('sibling-session-1');
      expect(sibling1.classList.contains('text-cyan-400')).toBe(true);
    });

    it('does not show dropdown button when only one sibling', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[{ id: 'session-1', name: 'Session 1' }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const dropdownButton = screen.queryByTestId('breadcrumb-dropdown-session-1');
      expect(dropdownButton).toBeFalsy();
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

    it('shows fork count indicator when multiple siblings', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
            { id: 'session-3', name: 'Session 3' },
          ]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const forkIndicator = screen.getByTestId('fork-count-indicator');
      expect(forkIndicator).toBeTruthy();
      expect(forkIndicator.textContent).toContain('3');
    });

    it('does not show fork count indicator when no siblings', () => {
      render(() => (
        <SessionBreadcrumbs
          workspaceName="My Workspace"
          sessionPath={[{ id: 'session-1', name: 'Session 1', isActive: true }]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      const forkIndicator = screen.queryByTestId('fork-count-indicator');
      expect(forkIndicator).toBeFalsy();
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

      expect(screen.getByTestId('breadcrumb-session-1')).toBeTruthy();
      expect(screen.getByTestId('breadcrumb-session-2')).toBeTruthy();
      expect(screen.getByTestId('breadcrumb-session-3')).toBeTruthy();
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
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
          ]}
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
          siblings={[
            { id: 'session-1', name: 'Session 1' },
            { id: 'session-2', name: 'Session 2' },
          ]}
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
          siblings={[]}
          onNavigate={() => {}}
          onWorkspaceClick={() => {}}
        />
      ));

      // Should not crash and should render normally
      const nav = screen.getByTestId('session-breadcrumbs');
      expect(nav).toBeTruthy();
    });
  });
});

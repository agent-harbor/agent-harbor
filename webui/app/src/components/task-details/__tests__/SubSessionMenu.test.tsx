/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18: SubSessionMenu Component Tests
 *
 * Comprehensive test suite for the SubSessionMenu component covering:
 * - Rendering session tree hierarchy
 * - Session selection
 * - Keyboard navigation
 * - Click outside handling
 * - Visual indicators
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import {
  SubSessionMenu,
  type SubSessionInfo,
  truncateSessionName,
  getTreeConnector,
  sortSessionsForTree,
  isLastSibling,
} from '../SubSessionMenu';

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
function createSessionHierarchy(): SubSessionInfo[] {
  return [
    {
      id: 'session-1',
      name: 'Main Session',
      depth: 0,
      parentId: null,
      hasChildren: true,
      createdAt: '2026-01-01T10:00:00Z',
    },
    {
      id: 'session-2',
      name: 'Fix authentication bug',
      depth: 1,
      parentId: 'session-1',
      hasChildren: true,
      createdAt: '2026-01-01T11:00:00Z',
    },
    {
      id: 'session-3',
      name: 'Add unit tests',
      depth: 1,
      parentId: 'session-1',
      hasChildren: false,
      createdAt: '2026-01-01T12:00:00Z',
    },
    {
      id: 'session-4',
      name: 'Add input validation',
      depth: 2,
      parentId: 'session-2',
      hasChildren: false,
      createdAt: '2026-01-01T13:00:00Z',
    },
  ];
}

// =============================================================================
// Helper Function Tests
// =============================================================================

describe('SubSessionMenu Helper Functions', () => {
  describe('truncateSessionName', () => {
    it('does not truncate short names', () => {
      expect(truncateSessionName('Short name')).toBe('Short name');
    });

    it('truncates long names with ellipsis', () => {
      const longName =
        'This is a very long session name that exceeds the maximum allowed length';
      const result = truncateSessionName(longName);
      expect(result.length).toBeLessThanOrEqual(43); // 40 + 3 for ellipsis
      expect(result.endsWith('...')).toBe(true);
    });

    it('handles exactly 40 character names', () => {
      const exactName = 'a'.repeat(40);
      expect(truncateSessionName(exactName)).toBe(exactName);
    });
  });

  describe('getTreeConnector', () => {
    it('returns empty string for depth 0', () => {
      expect(getTreeConnector(0, false)).toBe('');
      expect(getTreeConnector(0, true)).toBe('');
    });

    it('returns branch connector for non-last items', () => {
      expect(getTreeConnector(1, false)).toBe('├─');
    });

    it('returns corner connector for last items', () => {
      expect(getTreeConnector(1, true)).toBe('└─');
    });

    it('adds proper indentation for deeper levels', () => {
      expect(getTreeConnector(2, false)).toBe('  ├─');
      expect(getTreeConnector(3, true)).toBe('    └─');
    });
  });

  describe('sortSessionsForTree', () => {
    it('sorts sessions in depth-first order', () => {
      const sessions = createSessionHierarchy();
      // Shuffle the order
      const shuffled = [sessions[3]!, sessions[1]!, sessions[0]!, sessions[2]!];
      const sorted = sortSessionsForTree(shuffled);

      expect(sorted.map(s => s.id)).toEqual([
        'session-1', // root
        'session-2', // child of 1
        'session-4', // child of 2
        'session-3', // child of 1
      ]);
    });

    it('handles empty array', () => {
      expect(sortSessionsForTree([])).toEqual([]);
    });
  });

  describe('isLastSibling', () => {
    it('returns true for last sibling', () => {
      const sessions = createSessionHierarchy();
      const session3 = sessions.find(s => s.id === 'session-3')!;
      expect(isLastSibling(session3, sessions)).toBe(true);
    });

    it('returns false for non-last sibling', () => {
      const sessions = createSessionHierarchy();
      const session2 = sessions.find(s => s.id === 'session-2')!;
      expect(isLastSibling(session2, sessions)).toBe(false);
    });

    it('returns true for only child', () => {
      const sessions = createSessionHierarchy();
      const session4 = sessions.find(s => s.id === 'session-4')!;
      expect(isLastSibling(session4, sessions)).toBe(true);
    });
  });
});

// =============================================================================
// Component Tests
// =============================================================================

describe('SubSessionMenu Component', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Rendering', () => {
    it('does not render when closed', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={false}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      expect(screen.queryByTestId('sub-session-menu')).toBeFalsy();
    });

    it('renders when open', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const menu = screen.getByTestId('sub-session-menu');
      expect(menu).toBeTruthy();
    });

    it('renders all sessions in tree order', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      expect(screen.getByTestId('sub-session-item-session-1')).toBeTruthy();
      expect(screen.getByTestId('sub-session-item-session-2')).toBeTruthy();
      expect(screen.getByTestId('sub-session-item-session-3')).toBeTruthy();
      expect(screen.getByTestId('sub-session-item-session-4')).toBeTruthy();
    });

    it('renders header', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      expect(screen.getByText('Session Branches')).toBeTruthy();
    });

    it('shows empty state for no sessions', () => {
      render(() => (
        <SubSessionMenu
          sessions={[]}
          currentSessionId=""
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      expect(screen.getByText('No sub-sessions created yet')).toBeTruthy();
    });
  });

  describe('Current Session Highlighting', () => {
    it('highlights current session', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const currentItem = screen.getByTestId('sub-session-item-session-2');
      expect(currentItem.classList.contains('text-cyan-400')).toBe(true);
    });

    it('does not highlight non-current sessions', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const otherItem = screen.getByTestId('sub-session-item-session-3');
      expect(otherItem.classList.contains('text-cyan-400')).toBe(false);
    });
  });

  describe('Session Selection', () => {
    it('calls onSelect when session clicked', async () => {
      const onSelect = vi.fn();

      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={onSelect}
          onClose={() => {}}
        />
      ));

      const session3 = screen.getByTestId('sub-session-item-session-3');
      await fireEvent.click(session3);

      expect(onSelect).toHaveBeenCalledWith('session-3');
    });
  });

  describe('Positioning', () => {
    it('positions menu at specified coordinates', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 150, y: 250 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const menu = screen.getByTestId('sub-session-menu');
      expect(menu.style.left).toBe('150px');
      expect(menu.style.top).toBe('250px');
    });
  });

  describe('Accessibility', () => {
    it('has menu role', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const menu = screen.getByTestId('sub-session-menu');
      expect(menu.getAttribute('role')).toBe('menu');
    });

    it('has aria-label', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const menu = screen.getByTestId('sub-session-menu');
      expect(menu.getAttribute('aria-label')).toBe('Sub-session navigation menu');
    });

    it('session items have menuitem role', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const item = screen.getByTestId('sub-session-item-session-1');
      expect(item.getAttribute('role')).toBe('menuitem');
    });

    it('current session has aria-current', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const currentItem = screen.getByTestId('sub-session-item-session-2');
      expect(currentItem.getAttribute('aria-current')).toBe('true');
    });
  });

  describe('Session Names', () => {
    it('displays truncated long names', () => {
      const sessionsWithLongName: SubSessionInfo[] = [
        {
          id: 'session-long',
          name: 'This is a very long session name that should be truncated for display',
          depth: 0,
          parentId: null,
          hasChildren: false,
        },
      ];

      render(() => (
        <SubSessionMenu
          sessions={sessionsWithLongName}
          currentSessionId="session-long"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      const item = screen.getByTestId('sub-session-item-session-long');
      // The full name should be in the title attribute
      expect(item.getAttribute('title') || item.querySelector('[title]')).toBeTruthy();
    });
  });

  describe('Visual Indicators', () => {
    it('shows branch icon for sessions with children', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      // session-1 and session-2 have children
      const session1 = screen.getByTestId('sub-session-item-session-1');
      const session2 = screen.getByTestId('sub-session-item-session-2');

      // Check for branch icon (SVG with specific path)
      expect(session1.querySelector('svg')).toBeTruthy();
      expect(session2.querySelector('svg')).toBeTruthy();
    });
  });

  describe('Footer Hint', () => {
    it('shows keyboard navigation hint', () => {
      render(() => (
        <SubSessionMenu
          sessions={createSessionHierarchy()}
          currentSessionId="session-2"
          position={{ x: 100, y: 100 }}
          isOpen={true}
          onSelect={() => {}}
          onClose={() => {}}
        />
      ));

      // The footer contains keyboard hint text - using partial matches
      expect(screen.getByText(/Navigate/)).toBeTruthy();
      expect(screen.getByText(/Select/)).toBeTruthy();
      expect(screen.getByText(/Close/)).toBeTruthy();
    });
  });
});

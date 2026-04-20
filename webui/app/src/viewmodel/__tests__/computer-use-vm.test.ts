/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Computer Use / Desktop Automation ViewModel Tests
 *
 * Comprehensive test suite for computer use ViewModel functions:
 * - getNodeRoleIcon: icon mapping for accessibility roles
 * - formatBounds: bounding rectangle formatting
 * - flattenTree: tree flattening with depth info
 * - getSessionStatusColor: color mapping for session statuses
 * - truncateNodeName: name truncation with ellipsis
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getNodeRoleIcon,
  formatBounds,
  flattenTree,
  getSessionStatusColor,
  truncateNodeName,
  type AccessibilityNode,
  ALL_DESKTOP_SESSION_STATUSES,
  COMMON_ROLES,
} from '../computer-use-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createNode(overrides?: Partial<AccessibilityNode>): AccessibilityNode {
  return {
    id: 'node-1',
    role: 'button',
    name: 'Click Me',
    bounds: { x: 0, y: 0, width: 100, height: 50 },
    ...overrides,
  };
}

function createTree(): AccessibilityNode {
  return createNode({
    id: 'root',
    role: 'window',
    name: 'Main Window',
    children: [
      createNode({
        id: 'toolbar',
        role: 'toolbar',
        name: 'Main Toolbar',
        children: [
          createNode({ id: 'btn-1', role: 'button', name: 'Save' }),
          createNode({ id: 'btn-2', role: 'button', name: 'Open' }),
        ],
      }),
      createNode({
        id: 'content',
        role: 'group',
        name: 'Content Area',
        children: [createNode({ id: 'input-1', role: 'text-field', name: 'Search' })],
      }),
    ],
  });
}

// =============================================================================
// getNodeRoleIcon
// =============================================================================

describe('getNodeRoleIcon', () => {
  it('returns pointer for button', () => {
    expect(getNodeRoleIcon('button')).toBe('pointer');
  });

  it('returns app-window for window', () => {
    expect(getNodeRoleIcon('window')).toBe('app-window');
  });

  it('returns text-cursor for text-field', () => {
    expect(getNodeRoleIcon('text-field')).toBe('text-cursor');
  });

  it('returns check-square for checkbox', () => {
    expect(getNodeRoleIcon('checkbox')).toBe('check-square');
  });

  it('returns box for unknown roles', () => {
    expect(getNodeRoleIcon('custom-widget')).toBe('box');
  });

  it('returns a value for all common roles', () => {
    for (const role of COMMON_ROLES) {
      expect(getNodeRoleIcon(role)).toBeTruthy();
    }
  });
});

// =============================================================================
// formatBounds
// =============================================================================

describe('formatBounds', () => {
  it('formats zero bounds', () => {
    expect(formatBounds({ x: 0, y: 0, width: 0, height: 0 })).toBe('0,0 0x0');
  });

  it('formats typical bounds', () => {
    expect(formatBounds({ x: 10, y: 20, width: 200, height: 100 })).toBe('10,20 200x100');
  });

  it('formats large coordinates', () => {
    expect(formatBounds({ x: 1920, y: 1080, width: 3840, height: 2160 })).toBe(
      '1920,1080 3840x2160',
    );
  });
});

// =============================================================================
// flattenTree
// =============================================================================

describe('flattenTree', () => {
  it('handles a single node with no children', () => {
    const node = createNode();
    const flat = flattenTree(node);
    expect(flat).toHaveLength(1);
    expect(flat[0]!.depth).toBe(0);
    expect(flat[0]!.node.id).toBe('node-1');
  });

  it('flattens a tree with correct depths', () => {
    const tree = createTree();
    const flat = flattenTree(tree);
    // root(0) + toolbar(1) + btn-1(2) + btn-2(2) + content(1) + input-1(2)
    expect(flat).toHaveLength(6);
    expect(flat[0]!.depth).toBe(0); // root
    expect(flat[1]!.depth).toBe(1); // toolbar
    expect(flat[2]!.depth).toBe(2); // btn-1
    expect(flat[3]!.depth).toBe(2); // btn-2
    expect(flat[4]!.depth).toBe(1); // content
    expect(flat[5]!.depth).toBe(2); // input-1
  });

  it('preserves depth-first order', () => {
    const tree = createTree();
    const flat = flattenTree(tree);
    const ids = flat.map(f => f.node.id);
    expect(ids).toEqual(['root', 'toolbar', 'btn-1', 'btn-2', 'content', 'input-1']);
  });

  it('handles node with empty children array', () => {
    const node = createNode({ children: [] });
    const flat = flattenTree(node);
    expect(flat).toHaveLength(1);
  });

  it('supports custom initial depth', () => {
    const node = createNode();
    const flat = flattenTree(node, 5);
    expect(flat[0]!.depth).toBe(5);
  });
});

// =============================================================================
// getSessionStatusColor
// =============================================================================

describe('getSessionStatusColor', () => {
  it('returns success for active', () => {
    expect(getSessionStatusColor('active')).toBe('success');
  });

  it('returns warning for paused', () => {
    expect(getSessionStatusColor('paused')).toBe('warning');
  });

  it('returns muted for completed', () => {
    expect(getSessionStatusColor('completed')).toBe('muted');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_DESKTOP_SESSION_STATUSES) {
      expect(getSessionStatusColor(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// truncateNodeName
// =============================================================================

describe('truncateNodeName', () => {
  it('returns short names unchanged', () => {
    expect(truncateNodeName('Save')).toBe('Save');
  });

  it('returns names at exact max length unchanged', () => {
    const name = 'a'.repeat(40);
    expect(truncateNodeName(name)).toBe(name);
  });

  it('truncates names over max length with ellipsis', () => {
    const name = 'a'.repeat(50);
    const result = truncateNodeName(name);
    expect(result).toHaveLength(40);
    expect(result.endsWith('...')).toBe(true);
  });

  it('respects custom max length', () => {
    const result = truncateNodeName('Hello World', 8);
    expect(result).toBe('Hello...');
    expect(result).toHaveLength(8);
  });

  it('handles empty string', () => {
    expect(truncateNodeName('')).toBe('');
  });
});

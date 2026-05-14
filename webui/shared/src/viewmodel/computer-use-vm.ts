/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 11: Computer Use / Desktop Automation ViewModel
 *
 * Pure presentation ViewModel for the desktop session viewer. Handles
 * accessibility node icons, tree flattening, bounds formatting, session
 * status colors, and node name truncation.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: specs/Public/Computer-Use/Computer-Use.md
 *
 * **Usage**:
 * ```typescript
 * getNodeRoleIcon('button');          // 'pointer'
 * formatBounds({ x: 0, y: 0, width: 100, height: 50 }); // '0,0 100x50'
 * flattenTree(rootNode);             // flat array with depth info
 * getSessionStatusColor('active');   // 'success'
 * truncateNodeName('Very long...', 20); // 'Very long name tha...'
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Bounding rectangle for an accessibility node.
 */
export interface Bounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * Status of a desktop session.
 */
export type DesktopSessionStatus = 'active' | 'paused' | 'completed';

/**
 * An accessibility node with optional children.
 */
export interface AccessibilityNode {
  id: string;
  role: string;
  name: string;
  value?: string;
  children?: AccessibilityNode[];
  bounds: Bounds;
}

/**
 * A flattened accessibility node with depth information for tree rendering.
 */
export interface FlatAccessibilityNode {
  node: AccessibilityNode;
  depth: number;
}

// =============================================================================
// Constants
// =============================================================================

/** All valid desktop session statuses */
export const ALL_DESKTOP_SESSION_STATUSES: readonly DesktopSessionStatus[] = [
  'active',
  'paused',
  'completed',
] as const;

/** Common accessibility roles */
export const COMMON_ROLES: readonly string[] = [
  'window',
  'button',
  'text-field',
  'label',
  'checkbox',
  'radio',
  'menu',
  'menu-item',
  'list',
  'list-item',
  'tab',
  'slider',
  'image',
  'link',
  'toolbar',
  'dialog',
  'group',
] as const;

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns a semantic icon name for an accessibility node role.
 *
 * @param role - Accessibility role string
 * @returns Semantic icon name
 */
export function getNodeRoleIcon(role: string): string {
  switch (role) {
    case 'window':
      return 'app-window';
    case 'button':
      return 'pointer';
    case 'text-field':
      return 'text-cursor';
    case 'label':
      return 'tag';
    case 'checkbox':
      return 'check-square';
    case 'radio':
      return 'circle-dot';
    case 'menu':
      return 'menu';
    case 'menu-item':
      return 'menu';
    case 'list':
      return 'list';
    case 'list-item':
      return 'list';
    case 'tab':
      return 'layout';
    case 'slider':
      return 'sliders';
    case 'image':
      return 'image';
    case 'link':
      return 'external-link';
    case 'toolbar':
      return 'tool';
    case 'dialog':
      return 'message-square';
    case 'group':
      return 'folder';
    default:
      return 'box';
  }
}

/**
 * Formats bounding rectangle as a human-readable string.
 *
 * @param bounds - Bounding rectangle
 * @returns Formatted string like "10,20 200x100"
 */
export function formatBounds(bounds: Bounds): string {
  return `${bounds.x},${bounds.y} ${bounds.width}x${bounds.height}`;
}

/**
 * Flattens an accessibility tree into a linear array with depth information.
 * Performs a depth-first traversal.
 *
 * @param node - Root accessibility node
 * @param depth - Current depth (used for recursion, defaults to 0)
 * @returns Flat array of nodes with depth metadata
 */
export function flattenTree(node: AccessibilityNode, depth: number = 0): FlatAccessibilityNode[] {
  const result: FlatAccessibilityNode[] = [{ node, depth }];

  if (node.children) {
    for (const child of node.children) {
      result.push(...flattenTree(child, depth + 1));
    }
  }

  return result;
}

/**
 * Returns a semantic color name for a desktop session status.
 *
 * @param status - Desktop session status
 * @returns Semantic color name
 */
export function getSessionStatusColor(status: DesktopSessionStatus): string {
  switch (status) {
    case 'active':
      return 'success';
    case 'paused':
      return 'warning';
    case 'completed':
      return 'muted';
    default:
      return 'muted';
  }
}

/**
 * Truncates a node name to a maximum length, appending ellipsis if truncated.
 *
 * @param name - Node name to truncate
 * @param max - Maximum length (defaults to 40)
 * @returns Truncated name string
 */
export function truncateNodeName(name: string, max: number = 40): string {
  if (name.length <= max) {
    return name;
  }
  return name.slice(0, max - 3) + '...';
}

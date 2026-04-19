/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SubSessionMenu.
 *
 * These stories render SubSessionMenu directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises
 * a specific visual state of the sub-session navigation menu.
 *
 * States covered:
 * - Basic tree hierarchy
 * - Deep nesting (3+ levels)
 * - Many siblings
 * - Long session names
 * - Empty state
 * - Single session
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SubSessionMenu, type SubSessionInfo } from './SubSessionMenu';

// =============================================================================
// Test Data
// =============================================================================

const basicHierarchy: SubSessionInfo[] = [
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

const deepHierarchy: SubSessionInfo[] = [
  {
    id: 'session-1',
    name: 'Root Session',
    depth: 0,
    parentId: null,
    hasChildren: true,
    createdAt: '2026-01-01T10:00:00Z',
  },
  {
    id: 'session-2',
    name: 'Level 1 Branch',
    depth: 1,
    parentId: 'session-1',
    hasChildren: true,
    createdAt: '2026-01-01T11:00:00Z',
  },
  {
    id: 'session-3',
    name: 'Level 2 Branch',
    depth: 2,
    parentId: 'session-2',
    hasChildren: true,
    createdAt: '2026-01-01T12:00:00Z',
  },
  {
    id: 'session-4',
    name: 'Level 3 Leaf',
    depth: 3,
    parentId: 'session-3',
    hasChildren: false,
    createdAt: '2026-01-01T13:00:00Z',
  },
  {
    id: 'session-5',
    name: 'Another Level 3 Leaf',
    depth: 3,
    parentId: 'session-3',
    hasChildren: false,
    createdAt: '2026-01-01T14:00:00Z',
  },
];

const manySiblings: SubSessionInfo[] = [
  {
    id: 'session-1',
    name: 'Main Session',
    depth: 0,
    parentId: null,
    hasChildren: true,
    createdAt: '2026-01-01T10:00:00Z',
  },
  ...Array.from({ length: 8 }, (_, i) => ({
    id: `session-${i + 2}`,
    name: `Branch ${i + 1}: ${['Fix auth', 'Add tests', 'Refactor', 'Optimize', 'Document', 'Debug', 'Deploy', 'Review'][i]}`,
    depth: 1,
    parentId: 'session-1',
    hasChildren: i === 0,
    createdAt: `2026-01-0${Math.floor(i / 10) + 1}T${String(10 + i).padStart(2, '0')}:00:00Z`,
  })),
];

const longNames: SubSessionInfo[] = [
  {
    id: 'session-1',
    name: 'This is a very long session name that should be truncated for display in the menu',
    depth: 0,
    parentId: null,
    hasChildren: true,
    createdAt: '2026-01-01T10:00:00Z',
  },
  {
    id: 'session-2',
    name: 'Implement comprehensive input validation for all form fields including email, phone, and address',
    depth: 1,
    parentId: 'session-1',
    hasChildren: false,
    createdAt: '2026-01-01T11:00:00Z',
  },
  {
    id: 'session-3',
    name: 'Add unit tests for the authentication module covering login, logout, and password reset flows',
    depth: 1,
    parentId: 'session-1',
    hasChildren: false,
    createdAt: '2026-01-01T12:00:00Z',
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/SubSessionMenu',
  component: SubSessionMenu,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] h-[500px] p-4 bg-surface-page relative">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof SubSessionMenu>;

type Story = StoryObj<typeof SubSessionMenu>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Basic tree hierarchy with 2 levels.
 * Shows parent-child relationships and tree connectors.
 */
export const BasicHierarchy: Story = {
  args: {
    sessions: basicHierarchy,
    currentSessionId: 'session-2',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Deep nesting with 4 levels.
 * Demonstrates tree connectors at multiple depths.
 */
export const DeepNesting: Story = {
  args: {
    sessions: deepHierarchy,
    currentSessionId: 'session-4',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Many sibling sessions at the same level.
 * Tests scrolling behavior with many items.
 */
export const ManySiblings: Story = {
  args: {
    sessions: manySiblings,
    currentSessionId: 'session-4',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Sessions with long names that need truncation.
 * Names are truncated with ellipsis.
 */
export const LongNames: Story = {
  args: {
    sessions: longNames,
    currentSessionId: 'session-1',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Empty state with no sessions.
 * Shows the "no sub-sessions" message.
 */
export const EmptyState: Story = {
  args: {
    sessions: [],
    currentSessionId: '',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Single session (root only).
 */
export const SingleSession: Story = {
  args: {
    sessions: [basicHierarchy[0]!],
    currentSessionId: 'session-1',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Root session selected.
 * Shows the root highlighted.
 */
export const RootSelected: Story = {
  args: {
    sessions: basicHierarchy,
    currentSessionId: 'session-1',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Leaf session selected.
 * Shows a deep leaf node highlighted.
 */
export const LeafSelected: Story = {
  args: {
    sessions: basicHierarchy,
    currentSessionId: 'session-4',
    position: { x: 50, y: 50 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

/**
 * Interactive story with state.
 * Allows clicking to select different sessions.
 */
export const Interactive: Story = {
  render: () => {
    const [currentId, setCurrentId] = createSignal('session-2');
    const [isOpen, setIsOpen] = createSignal(true);

    return (
      <div class="relative">
        <button
          onClick={() => setIsOpen(true)}
          class="px-4 py-2 bg-cyan-500 text-black rounded font-medium mb-4"
        >
          Open Menu
        </button>
        <p class="text-heading mb-4">
          Current session: <span class="text-cyan-400">{currentId()}</span>
        </p>
        <SubSessionMenu
          sessions={basicHierarchy}
          currentSessionId={currentId()}
          position={{ x: 0, y: 100 }}
          isOpen={isOpen()}
          onSelect={id => {
            setCurrentId(id);
            console.log('Selected:', id);
          }}
          onClose={() => setIsOpen(false)}
        />
      </div>
    );
  },
};

/**
 * Different position.
 * Menu positioned at different coordinates.
 */
export const PositionedRight: Story = {
  args: {
    sessions: basicHierarchy,
    currentSessionId: 'session-2',
    position: { x: 250, y: 100 },
    isOpen: true,
    onSelect: id => console.log('Selected:', id),
    onClose: () => console.log('Close menu'),
  },
};

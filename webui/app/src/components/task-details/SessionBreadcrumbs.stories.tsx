/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SessionBreadcrumbs.
 *
 * These stories render SessionBreadcrumbs directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises
 * a specific visual state of the session breadcrumb navigation.
 *
 * States covered:
 * - Single session (root only)
 * - Two-level path (parent -> child)
 * - Deep path (3+ levels)
 * - With siblings dropdown
 * - Without siblings
 * - Long session names
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  SessionBreadcrumbs,
  type SessionPathEntry,
  type SiblingSession,
} from './SessionBreadcrumbs';

// =============================================================================
// Test Data
// =============================================================================

const singleSessionPath: SessionPathEntry[] = [
  { id: 'session-1', name: 'Main Session', isActive: true },
];

const twoLevelPath: SessionPathEntry[] = [
  { id: 'session-1', name: 'Main Session', isActive: false },
  { id: 'session-2', name: 'Fix Auth Bug', isActive: true },
];

const threeLevelPath: SessionPathEntry[] = [
  { id: 'session-1', name: 'Main Session', isActive: false },
  { id: 'session-2', name: 'Fix Auth Bug', isActive: false },
  { id: 'session-3', name: 'Add Validation', isActive: true },
];

const deepPath: SessionPathEntry[] = [
  { id: 'session-1', name: 'Main', isActive: false },
  { id: 'session-2', name: 'Auth Module', isActive: false },
  { id: 'session-3', name: 'Login Flow', isActive: false },
  { id: 'session-4', name: 'Error Handling', isActive: true },
];

const siblingSessions: SiblingSession[] = [
  { id: 'session-2', name: 'Fix Auth Bug' },
  { id: 'session-5', name: 'Add Unit Tests' },
  { id: 'session-6', name: 'Refactor Login' },
];

const manySiblings: SiblingSession[] = [
  { id: 'session-2', name: 'Branch 1: Auth' },
  { id: 'session-3', name: 'Branch 2: Tests' },
  { id: 'session-4', name: 'Branch 3: Refactor' },
  { id: 'session-5', name: 'Branch 4: Docs' },
  { id: 'session-6', name: 'Branch 5: CI/CD' },
  { id: 'session-7', name: 'Branch 6: Deploy' },
];

const longNamePath: SessionPathEntry[] = [
  { id: 'session-1', name: 'Main Session', isActive: false },
  {
    id: 'session-2',
    name: 'Implement comprehensive input validation for all form fields',
    isActive: true,
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/SessionBreadcrumbs',
  component: SessionBreadcrumbs,

  decorators: [
    (Story: () => any) => (
      <div class="w-[800px] p-4 bg-surface-page">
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
} satisfies Meta<typeof SessionBreadcrumbs>;

type Story = StoryObj<typeof SessionBreadcrumbs>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single session at root level.
 * Shows workspace link and one session.
 */
export const SingleSession: Story = {
  args: {
    workspaceName: 'my-project',
    sessionPath: singleSessionPath,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Two-level path.
 * Shows workspace -> parent -> current (active).
 */
export const TwoLevelPath: Story = {
  args: {
    workspaceName: 'agent-harbor',
    sessionPath: twoLevelPath,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Three-level path.
 * Shows workspace -> grandparent -> parent -> current.
 */
export const ThreeLevelPath: Story = {
  args: {
    workspaceName: 'my-app',
    sessionPath: threeLevelPath,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Deep path with 4 levels.
 * Shows depth indicator badge.
 */
export const DeepPath: Story = {
  args: {
    workspaceName: 'enterprise-app',
    sessionPath: deepPath,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * With sibling sessions dropdown.
 * Shows dropdown button and fork count indicator.
 */
export const WithSiblings: Story = {
  args: {
    workspaceName: 'my-project',
    sessionPath: twoLevelPath,
    siblings: siblingSessions,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * With many sibling sessions.
 * Tests scrollable dropdown.
 */
export const ManySiblings: Story = {
  args: {
    workspaceName: 'my-project',
    sessionPath: [
      { id: 'session-1', name: 'Main', isActive: false },
      { id: 'session-2', name: 'Branch 1: Auth', isActive: true },
    ],
    siblings: manySiblings,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Long session names.
 * Names should truncate with ellipsis.
 */
export const LongNames: Story = {
  args: {
    workspaceName: 'my-very-long-workspace-name-project',
    sessionPath: longNamePath,
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Without siblings (no dropdown).
 * Just shows breadcrumb path without dropdown button.
 */
export const WithoutSiblings: Story = {
  args: {
    workspaceName: 'solo-project',
    sessionPath: threeLevelPath,
    siblings: [{ id: 'session-3', name: 'Add Validation' }], // Only self, no dropdown
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Empty session path.
 * Shows only workspace link.
 */
export const EmptyPath: Story = {
  args: {
    workspaceName: 'empty-workspace',
    sessionPath: [],
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * Interactive story with state.
 * Allows clicking to navigate.
 */
export const Interactive: Story = {
  render: () => {
    const [currentPath, setCurrentPath] = createSignal<SessionPathEntry[]>(twoLevelPath);
    const [lastAction, setLastAction] = createSignal('');

    return (
      <div>
        <SessionBreadcrumbs
          workspaceName="interactive-project"
          sessionPath={currentPath()}
          siblings={siblingSessions}
          onNavigate={id => {
            setLastAction(`Navigated to session: ${id}`);
            // Simulate navigation by updating the active session
            setCurrentPath(
              currentPath().map(s => ({
                ...s,
                isActive: s.id === id,
              })),
            );
          }}
          onWorkspaceClick={() => {
            setLastAction('Navigated to workspace');
          }}
        />
        <div class="mt-4 p-2 bg-surface-overlay rounded text-sm text-primary">
          Last action: <span class="text-cyan-400">{lastAction() || 'None'}</span>
        </div>
      </div>
    );
  },
};

/**
 * Deep path with many siblings.
 * Combines depth indicator and fork count.
 */
export const DeepWithSiblings: Story = {
  args: {
    workspaceName: 'complex-project',
    sessionPath: deepPath,
    siblings: [
      { id: 'session-4', name: 'Error Handling' },
      { id: 'session-8', name: 'Logging' },
      { id: 'session-9', name: 'Retry Logic' },
      { id: 'session-10', name: 'Timeout Handling' },
    ],
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

/**
 * All parent sessions inactive.
 * Shows parent sessions in gray, current in cyan.
 */
export const ParentsInactive: Story = {
  args: {
    workspaceName: 'my-project',
    sessionPath: [
      { id: 'session-1', name: 'Planning', isActive: false },
      { id: 'session-2', name: 'Implementation', isActive: false },
      { id: 'session-3', name: 'Testing', isActive: false },
      { id: 'session-4', name: 'Current Task', isActive: true },
    ],
    onNavigate: id => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  },
};

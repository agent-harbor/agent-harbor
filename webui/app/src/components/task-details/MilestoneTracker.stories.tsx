/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for MilestoneTracker.
 *
 * Demonstrates milestone tracking with various states using
 * realistic platform milestones as reference.
 *
 * Stories: InProgress, AllCompleted, WithBlockedMilestones, EarlyStage
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { MilestoneTracker } from './MilestoneTracker';
import type { Milestone } from '~/viewmodel/milestone-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/MilestoneTracker',
  component: MilestoneTracker,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-6 bg-surface-page">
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
} satisfies Meta<typeof MilestoneTracker>;

type Story = StoryObj<typeof MilestoneTracker>;

// =============================================================================
// Fixtures
// =============================================================================

const inProgressMilestones: Milestone[] = [
  {
    id: 'm0',
    title: 'Platform Architecture',
    status: 'completed',
    completedAt: '2025-06-15T10:00:00Z',
    deliverables: [
      { text: 'Design system architecture', done: true },
      { text: 'Set up CI/CD pipeline', done: true },
      { text: 'Define API contracts', done: true },
    ],
  },
  {
    id: 'm1',
    title: 'User Authentication',
    status: 'completed',
    completedAt: '2025-08-01T10:00:00Z',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Implement OAuth provider', done: true },
      { text: 'Add session management', done: true },
      { text: 'Set up JWT token flow', done: true },
    ],
  },
  {
    id: 'm2',
    title: 'Authentication UI',
    status: 'completed',
    completedAt: '2025-09-15T10:00:00Z',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Login page', done: true },
      { text: 'Registration flow', done: true },
      { text: 'Password reset', done: true },
    ],
  },
  {
    id: 'm3',
    title: 'Platform Shell',
    status: 'in_progress',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Navigation layout', done: true },
      { text: 'Dashboard skeleton', done: true },
      { text: 'Settings panel', done: false },
      { text: 'Notification system', done: false },
    ],
  },
  {
    id: 'm4',
    title: 'Team Management',
    status: 'planned',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Team CRUD operations', done: false },
      { text: 'Role assignment', done: false },
      { text: 'Invitation flow', done: false },
    ],
  },
];

const allCompletedMilestones: Milestone[] = [
  {
    id: 'm0',
    title: 'Platform Architecture',
    status: 'completed',
    completedAt: '2025-06-15T10:00:00Z',
    deliverables: [
      { text: 'Design system architecture', done: true },
      { text: 'Set up CI/CD pipeline', done: true },
      { text: 'Define API contracts', done: true },
    ],
  },
  {
    id: 'm1',
    title: 'User Authentication',
    status: 'completed',
    completedAt: '2025-08-01T10:00:00Z',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Implement OAuth provider', done: true },
      { text: 'Add session management', done: true },
    ],
  },
  {
    id: 'm2',
    title: 'Authentication UI',
    status: 'completed',
    completedAt: '2025-09-15T10:00:00Z',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Login page', done: true },
      { text: 'Registration flow', done: true },
      { text: 'Password reset', done: true },
    ],
  },
];

const blockedMilestones: Milestone[] = [
  {
    id: 'm0',
    title: 'Platform Architecture',
    status: 'completed',
    completedAt: '2025-06-15T10:00:00Z',
    deliverables: [
      { text: 'Design system architecture', done: true },
      { text: 'Set up CI/CD pipeline', done: true },
    ],
  },
  {
    id: 'm1',
    title: 'User Authentication',
    status: 'in_progress',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Implement OAuth provider', done: true },
      { text: 'Add session management', done: false },
      { text: 'Set up JWT token flow', done: false },
    ],
  },
  {
    id: 'm2',
    title: 'Authentication UI',
    status: 'blocked',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Login page', done: false },
      { text: 'Registration flow', done: false },
      { text: 'Password reset', done: false },
    ],
  },
  {
    id: 'm3',
    title: 'Platform Shell',
    status: 'in_progress',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Navigation layout', done: true },
      { text: 'Dashboard skeleton', done: false },
    ],
  },
  {
    id: 'm4',
    title: 'Team Management',
    status: 'blocked',
    dependsOn: ['m1', 'm3'],
    deliverables: [
      { text: 'Team CRUD operations', done: false },
      { text: 'Role assignment', done: false },
    ],
  },
];

const earlyMilestones: Milestone[] = [
  {
    id: 'm0',
    title: 'Platform Architecture',
    status: 'in_progress',
    deliverables: [
      { text: 'Design system architecture', done: true },
      { text: 'Set up CI/CD pipeline', done: false },
      { text: 'Define API contracts', done: false },
    ],
  },
  {
    id: 'm1',
    title: 'User Authentication',
    status: 'planned',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Implement OAuth provider', done: false },
      { text: 'Add session management', done: false },
    ],
  },
  {
    id: 'm2',
    title: 'Authentication UI',
    status: 'planned',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Login page', done: false },
      { text: 'Registration flow', done: false },
    ],
  },
  {
    id: 'm3',
    title: 'Platform Shell',
    status: 'planned',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Navigation layout', done: false },
      { text: 'Dashboard skeleton', done: false },
    ],
  },
];

// =============================================================================
// Stories
// =============================================================================

/**
 * Mid-project state with 3 completed, 1 in progress, 1 planned milestones.
 */
export const InProgress: Story = {
  render: () => <MilestoneTracker milestones={inProgressMilestones} currentMilestone="m3" />,
};

/**
 * All milestones have been completed.
 */
export const AllCompleted: Story = {
  render: () => <MilestoneTracker milestones={allCompletedMilestones} />,
};

/**
 * Project with blocked milestones showing dependency warnings.
 */
export const WithBlockedMilestones: Story = {
  render: () => <MilestoneTracker milestones={blockedMilestones} currentMilestone="m1" />,
};

/**
 * Early stage project with only the first milestone in progress.
 */
export const EarlyStage: Story = {
  render: () => <MilestoneTracker milestones={earlyMilestones} currentMilestone="m0" />,
};

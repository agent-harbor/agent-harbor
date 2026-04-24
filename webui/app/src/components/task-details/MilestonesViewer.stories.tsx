/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for MilestonesViewer popup.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { MilestonesViewer } from './MilestonesViewer';
import type { Milestone } from '~/viewmodel/milestone-vm';

const mockMilestones: Milestone[] = [
  {
    id: 'M0',
    title: 'Environment Setup',
    status: 'completed',
    completedAt: '2026-04-24',
    deliverables: [
      { text: 'Project scaffolding', done: true },
      { text: 'CI pipeline', done: true },
      { text: 'Test framework', done: true },
    ],
  },
  {
    id: 'M1',
    title: 'User Authentication',
    status: 'completed',
    completedAt: '2026-04-24',
    deliverables: [
      { text: 'Email/password login', done: true },
      { text: 'OAuth2 with Google', done: true },
      { text: 'Password reset', done: true },
      { text: 'Session management', done: true },
    ],
  },
  {
    id: 'M2',
    title: 'Rate Limiting & Logging',
    status: 'in_progress',
    dependsOn: ['M1'],
    deliverables: [
      { text: 'Token bucket algorithm', done: true },
      { text: 'Redis storage backend', done: true },
      { text: 'Per-endpoint configuration', done: false },
      { text: 'Structured logging', done: false },
      { text: 'Log aggregation', done: false },
    ],
  },
  {
    id: 'M3',
    title: 'API Documentation',
    status: 'planned',
    dependsOn: ['M2'],
    deliverables: [
      { text: 'OpenAPI spec generation', done: false },
      { text: 'Swagger UI integration', done: false },
      { text: 'Example requests', done: false },
    ],
  },
];

export default {
  title: 'Task Details/MilestonesViewer',
  component: MilestonesViewer,

  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof MilestonesViewer>;

type Story = StoryObj<typeof MilestonesViewer>;

/** Milestone viewer popup with 4 milestones. */
export const Open: Story = {
  args: {
    isOpen: true,
    milestones: mockMilestones,
    currentMilestone: 'M2',
    taskName: 'OAuth2 Authentication',
    onClose: () => console.log('Close'),
  },
};

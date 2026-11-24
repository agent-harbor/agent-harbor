/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for TaskProgressViewer — unified milestones + sessions.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { TaskProgressViewer } from '@agent-harbor/webui-shared/components/task-details/TaskProgressViewer';
import type { Milestone } from '@agent-harbor/webui-shared/viewmodel/milestone-vm';
import type { SessionInfo } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';

const mockMilestones: Milestone[] = [
  {
    id: 'M0',
    title: 'Environment Setup',
    status: 'completed',
    completedAt: '2026-04-24',
    deliverables: [
      { text: 'Project scaffolding', done: true },
      { text: 'CI pipeline', done: true },
    ],
  },
  {
    id: 'M1',
    title: 'User Authentication',
    status: 'completed',
    completedAt: '2026-04-24',
    deliverables: [
      { text: 'Email/password login', done: true },
      { text: 'OAuth2', done: true },
    ],
  },
  {
    id: 'M2',
    title: 'Rate Limiting',
    status: 'in_progress',
    dependsOn: ['M1'],
    deliverables: [
      { text: 'Token bucket', done: true },
      { text: 'Redis backend', done: false },
    ],
  },
  {
    id: 'M3',
    title: 'API Documentation',
    status: 'planned',
    dependsOn: ['M2'],
    deliverables: [{ text: 'OpenAPI spec', done: false }],
  },
];

const mockSessions: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'impl',
    name: 'Implement OAuth2',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:05:00Z',
  },
  {
    id: 'coord',
    name: 'Coordinator',
    parentIds: ['impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'rev-sec',
    name: 'Security Review',
    parentIds: ['impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:32:00Z',
  },
  {
    id: 'sup',
    name: 'Supervisor',
    parentIds: ['impl', 'rev-sec'],
    depth: 3,
    role: 'supervisor',
    status: 'running',
    createdAt: '2026-04-24T11:00:00Z',
  },
];

export default {
  title: 'Task Details/TaskProgressViewer',
  component: TaskProgressViewer,
  parameters: {
    layout: 'fullscreen',
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof TaskProgressViewer>;

type Story = StoryObj<typeof TaskProgressViewer>;

/** Unified viewer — starts on Milestones tab. */
export const MilestonesView: Story = {
  args: {
    isOpen: true,
    taskName: 'OAuth2 Authentication',
    milestones: mockMilestones,
    currentMilestone: 'M2',
    sessions: mockSessions,
    currentSessionId: 'sup',
    onNavigate: id => console.log('Navigate:', id),
    onClose: () => console.log('Close'),
  },
};

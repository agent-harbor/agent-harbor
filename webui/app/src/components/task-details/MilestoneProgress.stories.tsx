/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for MilestoneProgressBar and MilestoneDetailView.
 *
 * Demonstrates compact progress bar and expanded milestone list in
 * various states: empty, partial, fully completed, single, and blocked.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { MilestoneProgressResponse } from '~/lib/api';
import { MilestoneProgressBar, MilestoneDetailView } from './MilestoneProgress';

// =============================================================================
// Mock Data Fixtures
// =============================================================================

const emptyResponse: MilestoneProgressResponse = {
  taskId: 'task-001',
  files: [],
  pendingFeedback: [],
};

const singleMilestoneResponse: MilestoneProgressResponse = {
  taskId: 'task-002',
  files: [
    {
      path: 'specs/feature.milestones.org',
      title: 'Feature Implementation',
      currentMilestone: 'M0',
      status: 'in_progress',
      milestones: [
        {
          id: 'M0',
          title: 'Initial Setup',
          status: 'in_progress',
          deliverables: { done: 2, total: 4 },
          verifications: { passing: 1, failing: 0, pending: 3 },
        },
      ],
      summary: {
        totalMilestones: 1,
        completedMilestones: 0,
        progressPercent: 50,
        currentMilestoneTitle: 'Initial Setup',
      },
    },
  ],
  pendingFeedback: [],
};

const partialProgressResponse: MilestoneProgressResponse = {
  taskId: 'task-003',
  files: [
    {
      path: 'specs/webui.milestones.org',
      title: 'WebUI Backend Integration',
      currentMilestone: 'M2',
      status: 'in_progress',
      milestones: [
        {
          id: 'M0',
          title: 'REST Client API Methods',
          status: 'completed',
          deliverables: { done: 7, total: 7 },
          verifications: { passing: 5, failing: 0, pending: 0 },
        },
        {
          id: 'M1',
          title: 'Executor Dashboard Component',
          status: 'completed',
          deliverables: { done: 6, total: 6 },
          verifications: { passing: 3, failing: 0, pending: 0 },
        },
        {
          id: 'M2',
          title: 'Milestone Progress Integration',
          status: 'in_progress',
          deliverables: { done: 3, total: 8 },
          verifications: { passing: 1, failing: 0, pending: 3 },
        },
        {
          id: 'M3',
          title: 'Feedback Integration',
          status: 'planned',
          deliverables: { done: 0, total: 8 },
          verifications: { passing: 0, failing: 0, pending: 3 },
        },
        {
          id: 'M4',
          title: 'Task Diff Integration',
          status: 'planned',
          deliverables: { done: 0, total: 6 },
          verifications: { passing: 0, failing: 0, pending: 3 },
        },
      ],
      summary: {
        totalMilestones: 5,
        completedMilestones: 2,
        progressPercent: 40,
        currentMilestoneTitle: 'Milestone Progress Integration',
      },
    },
  ],
  pendingFeedback: [],
};

const fullyCompletedResponse: MilestoneProgressResponse = {
  taskId: 'task-004',
  files: [
    {
      path: 'specs/auth.milestones.org',
      title: 'Authentication System',
      status: 'completed',
      milestones: [
        {
          id: 'M0',
          title: 'OAuth2 Setup',
          status: 'completed',
          deliverables: { done: 5, total: 5 },
          verifications: { passing: 4, failing: 0, pending: 0 },
        },
        {
          id: 'M1',
          title: 'Session Management',
          status: 'completed',
          deliverables: { done: 4, total: 4 },
          verifications: { passing: 3, failing: 0, pending: 0 },
        },
        {
          id: 'M2',
          title: 'Token Refresh',
          status: 'completed',
          deliverables: { done: 3, total: 3 },
          verifications: { passing: 2, failing: 0, pending: 0 },
        },
      ],
      summary: {
        totalMilestones: 3,
        completedMilestones: 3,
        progressPercent: 100,
      },
    },
  ],
  pendingFeedback: [],
};

const blockedMilestoneResponse: MilestoneProgressResponse = {
  taskId: 'task-005',
  files: [
    {
      path: 'specs/deploy.milestones.org',
      title: 'Deployment Pipeline',
      currentMilestone: 'M1',
      status: 'in_progress',
      milestones: [
        {
          id: 'M0',
          title: 'CI/CD Setup',
          status: 'completed',
          deliverables: { done: 4, total: 4 },
          verifications: { passing: 3, failing: 0, pending: 0 },
        },
        {
          id: 'M1',
          title: 'Staging Environment',
          status: 'blocked',
          deliverables: { done: 1, total: 5 },
          verifications: { passing: 0, failing: 2, pending: 1 },
        },
        {
          id: 'M2',
          title: 'Production Deployment',
          status: 'planned',
          deliverables: { done: 0, total: 6 },
          verifications: { passing: 0, failing: 0, pending: 4 },
        },
      ],
      summary: {
        totalMilestones: 3,
        completedMilestones: 1,
        progressPercent: 33,
        currentMilestoneTitle: 'Staging Environment',
      },
    },
  ],
  pendingFeedback: [],
};

// =============================================================================
// Progress Bar Stories
// =============================================================================

export default {
  title: 'Components/TaskDetails/MilestoneProgressBar',
  component: MilestoneProgressBar,

  parameters: {
    layout: 'centered',
  },

  decorators: [
    (Story: () => any) => (
      <div class="w-80 bg-[#0d1117] p-4 rounded-xl border border-gray-800">
        <Story />
      </div>
    ),
  ],

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof MilestoneProgressBar>;

type BarStory = StoryObj<typeof MilestoneProgressBar>;

/** No milestone data available. Nothing is rendered. */
export const Empty: BarStory = {
  args: {
    data: emptyResponse,
  },
};

/** A single milestone in progress. */
export const SingleMilestone: BarStory = {
  args: {
    data: singleMilestoneResponse,
  },
};

/** Two of five milestones completed, with the third in progress. */
export const PartialProgress: BarStory = {
  args: {
    data: partialProgressResponse,
  },
};

/** All milestones completed, 100% progress bar. */
export const FullyCompleted: BarStory = {
  args: {
    data: fullyCompletedResponse,
  },
};

/** One milestone blocked with failing tests. */
export const BlockedMilestone: BarStory = {
  args: {
    data: blockedMilestoneResponse,
  },
};

// =============================================================================
// Detail View Stories
// =============================================================================

export const DetailEmpty: StoryObj<typeof MilestoneDetailView> = {
  render: () => (
    <div class="w-96 bg-[#0d1117] p-4 rounded-xl border border-gray-800">
      <MilestoneDetailView data={emptyResponse} />
    </div>
  ),
  name: 'Detail: Empty',
};

export const DetailSingleMilestone: StoryObj<typeof MilestoneDetailView> = {
  render: () => (
    <div class="w-96 bg-[#0d1117] p-4 rounded-xl border border-gray-800">
      <MilestoneDetailView data={singleMilestoneResponse} />
    </div>
  ),
  name: 'Detail: Single Milestone',
};

export const DetailPartialProgress: StoryObj<typeof MilestoneDetailView> = {
  render: () => (
    <div class="w-96 bg-[#0d1117] p-4 rounded-xl border border-gray-800">
      <MilestoneDetailView data={partialProgressResponse} />
    </div>
  ),
  name: 'Detail: Partial Progress',
};

export const DetailFullyCompleted: StoryObj<typeof MilestoneDetailView> = {
  render: () => (
    <div class="w-96 bg-[#0d1117] p-4 rounded-xl border border-gray-800">
      <MilestoneDetailView data={fullyCompletedResponse} />
    </div>
  ),
  name: 'Detail: Fully Completed',
};

export const DetailBlockedMilestone: StoryObj<typeof MilestoneDetailView> = {
  render: () => (
    <div class="w-96 bg-[#0d1117] p-4 rounded-xl border border-gray-800">
      <MilestoneDetailView data={blockedMilestoneResponse} />
    </div>
  ),
  name: 'Detail: Blocked Milestone',
};

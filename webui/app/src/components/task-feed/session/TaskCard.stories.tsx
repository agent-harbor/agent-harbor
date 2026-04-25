/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the redesigned TaskCard.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { TaskCard } from './TaskCard';

export default {
  title: 'Task Feed/TaskCard',
  component: TaskCard,
  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof TaskCard>;

type Story = StoryObj<typeof TaskCard>;

/** Active task with progress and activity. */
export const Running: Story = {
  args: {
    taskId: 'task-1',
    title: 'Implement OAuth2 authentication with refresh tokens',
    agentName: 'Claude Opus 4.6',
    currentMilestone: 'Rate Limiting',
    progress: { completed: 2, total: 5 },
    executiveSummary: 'M2/5 — switched from Redis to in-process token bucket due to latency',
    inputState: 'normal',
    status: 'running',
    activity: [
      { text: 'Analyzing rate limiting strategies', type: 'thinking', elapsed: '30s' },
      { text: 'npm test -- --filter=rate-limit', type: 'tool', elapsed: '2m' },
      { text: 'src/middleware/rate-limiter.ts (+45 -12)', type: 'file_edit', elapsed: '4m' },
    ],
    onClick: () => console.log('Click'),
    onProgressClick: () => console.log('Progress'),
    onStop: () => console.log('Stop'),
  },
};

/** Task blocked — agent stopped, needs input. */
export const Blocked: Story = {
  args: {
    taskId: 'task-2',
    title: 'Migrate database schema and update API endpoints',
    agentName: 'Claude Opus 4.6',
    currentMilestone: 'Schema Migration',
    progress: { completed: 1, total: 3 },
    executiveSummary: 'M1/3 — destructive migration pending user approval',
    inputState: 'blocked',
    status: 'paused',
    feedbackPreview: 'Drop users_v1 table (2.3M rows)?',
    activity: [
      { text: 'Waiting for user confirmation', type: 'thinking', elapsed: '15m' },
      { text: 'pg_dump users_v1 > backup.sql', type: 'tool', elapsed: '18m' },
      { text: 'migrations/003_drop_v1.sql (+5)', type: 'file_edit', elapsed: '20m' },
    ],
    onClick: () => console.log('Click'),
    onProgressClick: () => console.log('Progress'),
  },
};

/** Task with async feedback request. */
export const Feedback: Story = {
  args: {
    taskId: 'task-3',
    title: 'Add real-time collaboration with WebSocket support',
    agentName: 'Gemini Pro',
    currentMilestone: 'WebSocket Protocol',
    progress: { completed: 3, total: 7 },
    executiveSummary:
      'M3/7 — evaluating Socket.io vs raw WebSocket. CRDTs for conflict resolution.',
    inputState: 'feedback',
    status: 'running',
    feedbackPreview: 'Which transport: Socket.io or raw WS?',
    activity: [
      { text: 'Benchmarking WebSocket libraries', type: 'tool', elapsed: '1m' },
      { text: 'Reading Socket.io documentation', type: 'read', elapsed: '3m' },
      { text: 'src/realtime/ws-server.ts (+120)', type: 'file_edit', elapsed: '8m' },
    ],
    onClick: () => console.log('Click'),
    onProgressClick: () => console.log('Progress'),
    onStop: () => console.log('Stop'),
  },
};

/** Completed task — compact. */
export const Completed: Story = {
  args: {
    taskId: 'task-4',
    title: 'Fix TypeScript compilation errors in dashboard',
    agentName: 'Claude Sonnet 4.6',
    progress: { completed: 1, total: 1 },
    inputState: 'normal',
    status: 'completed',
    activity: [],
    onClick: () => console.log('Click'),
  },
};

/** All card states together for comparison. */
export const AllStates: Story = {
  render: () => (
    <div class="space-y-3">
      <TaskCard
        taskId="1"
        title="Implement OAuth2 authentication"
        agentName="Claude Opus 4.6"
        currentMilestone="Rate Limiting"
        progress={{ completed: 2, total: 5 }}
        executiveSummary="M2/5 — in-process token bucket, Redis deferred"
        inputState="normal"
        status="running"
        activity={[
          { text: 'Running rate limit benchmarks', type: 'tool', elapsed: '30s' },
          { text: 'Optimizing token bucket algo', type: 'thinking', elapsed: '2m' },
          { text: 'src/rate-limiter.ts (+45 -12)', type: 'file_edit', elapsed: '5m' },
        ]}
        onStop={() => {}}
      />
      <TaskCard
        taskId="2"
        title="Migrate database schema"
        agentName="Claude Opus 4.6"
        currentMilestone="Schema Migration"
        progress={{ completed: 1, total: 3 }}
        executiveSummary="M1/3 — destructive migration pending"
        inputState="blocked"
        status="paused"
        feedbackPreview="Drop users_v1 table?"
        activity={[
          { text: 'Waiting for confirmation', type: 'thinking', elapsed: '15m' },
          { text: 'pg_dump backup completed', type: 'tool', elapsed: '18m' },
        ]}
      />
      <TaskCard
        taskId="3"
        title="Add WebSocket collaboration"
        agentName="Gemini Pro"
        currentMilestone="WS Protocol"
        progress={{ completed: 3, total: 7 }}
        inputState="feedback"
        status="running"
        feedbackPreview="Socket.io vs raw WS?"
        activity={[
          { text: 'Benchmarking transports', type: 'tool', elapsed: '1m' },
          { text: 'src/ws-server.ts (+120)', type: 'file_edit', elapsed: '8m' },
        ]}
        onStop={() => {}}
      />
      <TaskCard
        taskId="4"
        title="Fix TS compilation errors"
        agentName="Claude Sonnet 4.6"
        progress={{ completed: 1, total: 1 }}
        inputState="normal"
        status="completed"
        activity={[]}
      />
    </div>
  ),
};

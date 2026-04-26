/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the adaptive TaskCard.
 *
 * Shows card behavior across size tiers (hero/expanded/compact),
 * execution phases (research/planning/implementation/review),
 * and varying task counts (1, 2, 3, 6).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  TaskCard,
  type TaskCardProps,
  type ResearchThread,
  type FeatureCatalogSummary,
  type MilestoneInfo,
} from './TaskCard';

export default {
  title: 'Task Feed/TaskCard',
  component: TaskCard,
  decorators: [
    (Story: () => any) => (
      <div class="p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof TaskCard>;

type Story = StoryObj<typeof TaskCard>;

// =============================================================================
// Shared mock data
// =============================================================================

const researchThreads: ResearchThread[] = [
  {
    id: 'r1',
    query: 'Canvas rendering engines: Fabric.js vs Konva vs raw Canvas2D',
    status: 'completed',
  },
  { id: 'r2', query: 'CRDT libraries for real-time collaboration', status: 'active' },
  { id: 'r3', query: 'Vector graphics file formats: SVG vs custom binary', status: 'active' },
  { id: 'r4', query: 'WebSocket vs WebRTC for multi-user editing', status: 'completed' },
  {
    id: 'r5',
    query: 'Undo/redo architecture patterns for collaborative editors',
    status: 'active',
  },
  { id: 'r6', query: 'Zoom/pan performance with 10k+ objects', status: 'completed' },
];

const featureCatalog: FeatureCatalogSummary = {
  totalFeatures: 24,
  byStatus: { proposed: 10, approved: 6, inProgress: 5, completed: 3 },
  topFeatures: [
    { name: 'Canvas Rendering Engine', priority: 'P1' },
    { name: 'Shape Tools (rect, ellipse, line)', priority: 'P1' },
    { name: 'Layer Management', priority: 'P2' },
    { name: 'Text Editing', priority: 'P2' },
    { name: 'Real-Time Collaboration', priority: 'P3' },
    { name: 'Export (PNG, SVG, PDF)', priority: 'P3' },
    { name: 'Component Library', priority: 'P4' },
    { name: 'Version History', priority: 'P5' },
  ],
};

const milestones: MilestoneInfo[] = [
  { name: 'Project Setup & Canvas', status: 'completed' },
  { name: 'Shape Tools', status: 'completed' },
  { name: 'Layer System', status: 'in_progress' },
  { name: 'Text Editing', status: 'pending' },
  { name: 'Selection & Transform', status: 'pending' },
  { name: 'Export Formats', status: 'pending' },
  { name: 'Real-Time Sync', status: 'pending' },
];

const implActivity = [
  { text: 'Implementing layer z-index reordering', type: 'thinking' as const, elapsed: '30s' },
  { text: 'npm test -- --filter=layers', type: 'tool' as const, elapsed: '2m' },
  { text: 'src/canvas/layers.ts (+85 -12)', type: 'file_edit' as const, elapsed: '4m' },
  { text: 'Reading Konva layer docs', type: 'read' as const, elapsed: '6m' },
  { text: 'src/canvas/renderer.ts (+30 -5)', type: 'file_edit' as const, elapsed: '8m' },
];

// =============================================================================
// Individual card stories (compact, 500px width)
// =============================================================================

/** Active task — compact (default). */
export const CompactRunning: Story = {
  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],
  args: {
    taskId: 'task-1',
    title: 'Implement OAuth2 authentication with refresh tokens',
    agentName: 'Claude Opus 4.6',
    currentMilestone: 'Rate Limiting',
    progress: { completed: 2, total: 5 },
    executiveSummary: 'M2/5 — switched from Redis to in-process token bucket due to latency',
    inputState: 'normal',
    status: 'running',
    phase: 'implementation',
    activity: implActivity.slice(0, 3),
    onStop: () => console.log('Stop'),
  },
};

/** Completed task — compact. */
export const CompactCompleted: Story = {
  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],
  args: {
    taskId: 'task-4',
    title: 'Fix TypeScript compilation errors in dashboard',
    agentName: 'Claude Sonnet 4.6',
    progress: { completed: 1, total: 1 },
    inputState: 'normal',
    status: 'completed',
    activity: [],
  },
};

// =============================================================================
// Hero card — single task, maximum detail
// =============================================================================

/** Hero card: research phase with active threads. */
export const HeroResearch: Story = {
  args: {
    taskId: 'hero-research',
    title: 'Build me a Figma clone — collaborative design tool with real-time editing',
    agentName: 'Claude Opus 4.6',
    cardSize: 'hero',
    phase: 'research',
    elapsed: '12m',
    progress: { completed: 0, total: 0 },
    executiveSummary:
      'Conducting broad feature discovery across canvas rendering, collaboration, and export',
    inputState: 'normal',
    status: 'running',
    researchThreads: researchThreads,
    activity: [
      {
        text: 'Searching: "canvas rendering library comparison 2026"',
        type: 'tool',
        elapsed: '30s',
      },
      { text: 'Analyzing Fabric.js API surface', type: 'thinking', elapsed: '2m' },
      { text: 'Searching: "CRDT operational transform comparison"', type: 'tool', elapsed: '4m' },
      { text: 'Reading Yjs documentation', type: 'read', elapsed: '6m' },
    ],
    onStop: () => console.log('Stop'),
  },
};

/** Hero card: planning phase with feature catalog building up. */
export const HeroPlanning: Story = {
  args: {
    taskId: 'hero-planning',
    title: 'Build me a Figma clone — collaborative design tool with real-time editing',
    agentName: 'Claude Opus 4.6',
    cardSize: 'hero',
    phase: 'planning',
    elapsed: '45m',
    progress: { completed: 0, total: 7 },
    currentMilestone: 'Creating milestone plan',
    executiveSummary:
      'Feature catalog complete (24 features). Building milestone plan from P1-P3 features.',
    inputState: 'feedback',
    feedbackPreview: 'Review feature priorities before planning?',
    status: 'running',
    featureCatalog: featureCatalog,
    activity: [
      { text: 'Generating milestone plan from feature graph', type: 'thinking', elapsed: '1m' },
      { text: 'specs/features/canvas-rendering.org', type: 'file_edit', elapsed: '3m' },
      { text: 'specs/features/Feature-Index.org', type: 'file_edit', elapsed: '5m' },
    ],
    onStop: () => console.log('Stop'),
  },
};

/** Hero card: implementation phase with milestone timeline. */
export const HeroImplementation: Story = {
  args: {
    taskId: 'hero-impl',
    title: 'Build me a Figma clone — collaborative design tool with real-time editing',
    agentName: 'Claude Opus 4.6',
    cardSize: 'hero',
    phase: 'implementation',
    elapsed: '2h 15m',
    progress: { completed: 2, total: 7 },
    currentMilestone: 'Layer System',
    executiveSummary:
      'M3/7 — Layer z-ordering working, drag-reorder next. Canvas perf at 60fps with 500 objects.',
    inputState: 'normal',
    status: 'running',
    milestones: milestones,
    activity: implActivity,
    onStop: () => console.log('Stop'),
  },
};

// =============================================================================
// Adaptive grid stories — varying task counts
// =============================================================================

const heroTask: TaskCardProps = {
  taskId: 'solo',
  title: 'Build me a Figma clone — collaborative design tool with real-time editing',
  agentName: 'Claude Opus 4.6',
  cardSize: 'hero',
  phase: 'research',
  elapsed: '12m',
  progress: { completed: 0, total: 0 },
  executiveSummary:
    'Conducting broad feature discovery across canvas rendering, collaboration, and export',
  inputState: 'normal',
  status: 'running',
  researchThreads: researchThreads,
  activity: [
    { text: 'Searching: "canvas rendering library comparison 2026"', type: 'tool', elapsed: '30s' },
    { text: 'Analyzing Fabric.js API surface', type: 'thinking', elapsed: '2m' },
    { text: 'Searching: "CRDT operational transform comparison"', type: 'tool', elapsed: '4m' },
    { text: 'Reading Yjs documentation', type: 'read', elapsed: '6m' },
    { text: 'Comparing WebSocket libraries', type: 'thinking', elapsed: '8m' },
  ],
  onStop: () => {},
};

const expandedTask1: TaskCardProps = {
  taskId: 'exp-1',
  title: 'Build me a Figma clone',
  agentName: 'Claude Opus 4.6',
  cardSize: 'expanded',
  phase: 'implementation',
  elapsed: '2h 15m',
  progress: { completed: 2, total: 7 },
  currentMilestone: 'Layer System',
  executiveSummary: 'M3/7 — Layer z-ordering working, drag-reorder next',
  inputState: 'normal',
  status: 'running',
  milestones: milestones,
  activity: implActivity.slice(0, 4),
  onStop: () => {},
};

const expandedTask2: TaskCardProps = {
  taskId: 'exp-2',
  title: 'Refactor authentication to use OAuth2 with PKCE flow',
  agentName: 'Claude Opus 4.6',
  cardSize: 'expanded',
  phase: 'review',
  elapsed: '45m',
  progress: { completed: 3, total: 3 },
  currentMilestone: 'Final Review',
  executiveSummary: 'All milestones complete, 2/3 reviewers approved',
  inputState: 'feedback',
  feedbackPreview: 'Security reviewer flagged token storage approach',
  status: 'running',
  activity: [
    { text: 'Security review: token storage analysis', type: 'thinking', elapsed: '5m' },
    { text: 'src/auth/token-store.ts reviewed', type: 'read', elapsed: '8m' },
  ],
  onStop: () => {},
};

const expandedTask3: TaskCardProps = {
  taskId: 'exp-3',
  title: 'Set up CI/CD pipeline with ARM64 support',
  agentName: 'Gemini Pro',
  cardSize: 'expanded',
  phase: 'planning',
  elapsed: '10m',
  progress: { completed: 0, total: 4 },
  currentMilestone: 'Planning',
  executiveSummary: 'Building feature catalog for CI pipeline components',
  inputState: 'normal',
  status: 'running',
  featureCatalog: {
    totalFeatures: 8,
    byStatus: { proposed: 3, approved: 3, inProgress: 2, completed: 0 },
    topFeatures: [
      { name: 'Docker Multi-Arch Build', priority: 'P1' },
      { name: 'GitHub Actions Matrix', priority: 'P1' },
      { name: 'Test Parallelization', priority: 'P2' },
      { name: 'Artifact Caching', priority: 'P3' },
    ],
  },
  activity: [
    { text: 'Analyzing Dockerfile for multi-arch support', type: 'thinking', elapsed: '2m' },
    { text: '.github/workflows/ci.yml', type: 'read', elapsed: '4m' },
  ],
  onStop: () => {},
};

const compactTasks: TaskCardProps[] = [
  {
    taskId: 'c1',
    title: 'Add unit tests for authentication module',
    agentName: 'Claude Opus 4.6',
    currentMilestone: 'Test Coverage',
    progress: { completed: 1, total: 3 },
    executiveSummary: 'M1/3 — auth module, targeting 80% coverage',
    inputState: 'normal',
    status: 'running',
    phase: 'implementation',
    activity: [
      { text: 'Analyzing test coverage gaps', type: 'thinking', elapsed: '30s' },
      { text: 'npx vitest run tests/auth/', type: 'tool', elapsed: '2m' },
      { text: 'tests/auth.test.ts (+50 -0)', type: 'file_edit', elapsed: '4m' },
    ],
    onStop: () => {},
  },
  {
    taskId: 'c2',
    title: 'Fix TypeScript compilation errors in dashboard',
    agentName: 'Claude Sonnet 4.6',
    progress: { completed: 1, total: 1 },
    executiveSummary: 'Completed — 3 files fixed (+42 -18), 12 min',
    inputState: 'normal',
    status: 'completed',
    activity: [],
  },
  {
    taskId: 'c3',
    title: 'Refactor database queries for better performance',
    agentName: 'Claude Opus 4.6',
    currentMilestone: 'Query Optimization',
    progress: { completed: 0, total: 2 },
    executiveSummary: 'M0/2 — profiling slow queries with EXPLAIN ANALYZE',
    inputState: 'normal',
    status: 'running',
    phase: 'implementation',
    activity: [
      { text: 'Identifying slow queries', type: 'thinking', elapsed: '1m' },
      { text: 'psql -c "EXPLAIN ANALYZE ..."', type: 'tool', elapsed: '3m' },
    ],
    onStop: () => {},
  },
  {
    taskId: 'c4',
    title: 'Deploy application to staging environment',
    agentName: 'Claude Opus 4.6',
    progress: { completed: 0, total: 1 },
    inputState: 'normal',
    status: 'failed',
    executiveSummary: 'Docker build failed — missing env variables',
    activity: [{ text: 'docker build failed with exit code 1', type: 'tool', elapsed: '25m' }],
  },
  {
    taskId: 'c5',
    title: 'Migrate user table schema and update API endpoints',
    agentName: 'Claude Opus 4.6',
    currentMilestone: 'Schema Migration',
    progress: { completed: 1, total: 3 },
    executiveSummary: 'M1/3 — destructive migration pending approval',
    inputState: 'blocked',
    status: 'paused',
    phase: 'implementation',
    feedbackPreview: 'Drop users_v1 table (2.3M rows)?',
    activity: [
      { text: 'Waiting for user confirmation', type: 'thinking', elapsed: '15m' },
      { text: 'pg_dump backup completed', type: 'tool', elapsed: '18m' },
      { text: 'migrations/003_drop_v1.sql', type: 'file_edit', elapsed: '20m' },
    ],
  },
  {
    taskId: 'c6',
    title: 'Update CI pipeline for ARM64 builds',
    agentName: 'Gemini Pro',
    currentMilestone: 'CI Configuration',
    progress: { completed: 2, total: 4 },
    executiveSummary: 'M2/4 — ARM64 cross-compile working, testing matrix next',
    inputState: 'feedback',
    status: 'running',
    phase: 'implementation',
    feedbackPreview: 'Use QEMU or native runners?',
    activity: [
      { text: 'Configuring GitHub Actions matrix', type: 'file_edit', elapsed: '45s' },
      { text: '.github/workflows/ci.yml (+30)', type: 'file_edit', elapsed: '2m' },
      { text: 'Reading ARM64 runner docs', type: 'read', elapsed: '5m' },
    ],
    onStop: () => {},
  },
];

// =============================================================================
// Adaptive grid stories
// =============================================================================

/** 1 task = Hero card. Full-width with research threads and rich detail. */
export const Grid1Task: Story = {
  render: () => (
    <div class="max-w-[1400px] mx-auto">
      <TaskCard {...heroTask} />
    </div>
  ),
};

/** 2 tasks = Expanded cards. Side by side with phase panels. */
export const Grid2Tasks: Story = {
  render: () => (
    <div class="max-w-[1400px] mx-auto grid grid-cols-2 gap-4 items-start">
      <TaskCard {...expandedTask1} />
      <TaskCard {...expandedTask2} />
    </div>
  ),
};

/** 3 tasks = Expanded cards. Research + implementation + planning. */
export const Grid3Tasks: Story = {
  render: () => (
    <div class="max-w-[1400px] mx-auto grid grid-cols-3 gap-4 items-start">
      <TaskCard {...expandedTask1} />
      <TaskCard {...expandedTask2} />
      <TaskCard {...expandedTask3} />
    </div>
  ),
};

/** 4+ tasks = Compact cards. Auto-fill responsive grid. */
export const Grid6Tasks: Story = {
  render: () => (
    <div
      class="max-w-[1400px] mx-auto grid gap-3 items-start"
      style={{ 'grid-template-columns': 'repeat(auto-fill, minmax(320px, 1fr))' }}
    >
      {compactTasks.map(t => (
        <TaskCard {...t} />
      ))}
    </div>
  ),
};

/** All card states together for comparison (compact, 500px). */
export const AllStates: Story = {
  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],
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
        phase="implementation"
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

/** Phase comparison — same task across all execution phases (expanded). */
export const PhaseComparison: Story = {
  render: () => (
    <div class="max-w-[1400px] mx-auto grid grid-cols-2 gap-4 items-start">
      <TaskCard
        taskId="phase-research"
        title="Build me a Figma clone"
        agentName="Claude Opus 4.6"
        cardSize="expanded"
        phase="research"
        elapsed="12m"
        progress={{ completed: 0, total: 0 }}
        executiveSummary="Broad feature discovery — 6 research threads"
        inputState="normal"
        status="running"
        researchThreads={researchThreads.slice(0, 4)}
        activity={[
          { text: 'Searching canvas libraries', type: 'tool', elapsed: '2m' },
          { text: 'Comparing CRDT approaches', type: 'thinking', elapsed: '5m' },
        ]}
        onStop={() => {}}
      />
      <TaskCard
        taskId="phase-planning"
        title="Build me a Figma clone"
        agentName="Claude Opus 4.6"
        cardSize="expanded"
        phase="planning"
        elapsed="45m"
        progress={{ completed: 0, total: 7 }}
        executiveSummary="24 features discovered, building milestone plan"
        inputState="normal"
        status="running"
        featureCatalog={featureCatalog}
        activity={[
          { text: 'Generating milestone plan', type: 'thinking', elapsed: '1m' },
          { text: 'Feature-Index.org updated', type: 'file_edit', elapsed: '3m' },
        ]}
        onStop={() => {}}
      />
      <TaskCard
        taskId="phase-impl"
        title="Build me a Figma clone"
        agentName="Claude Opus 4.6"
        cardSize="expanded"
        phase="implementation"
        elapsed="2h 15m"
        progress={{ completed: 2, total: 7 }}
        currentMilestone="Layer System"
        executiveSummary="M3/7 — Layer z-ordering working"
        inputState="normal"
        status="running"
        milestones={milestones.slice(0, 5)}
        activity={implActivity.slice(0, 4)}
        onStop={() => {}}
      />
      <TaskCard
        taskId="phase-review"
        title="Build me a Figma clone"
        agentName="Claude Opus 4.6"
        cardSize="expanded"
        phase="review"
        elapsed="3h"
        progress={{ completed: 7, total: 7 }}
        currentMilestone="Final Review"
        executiveSummary="All milestones complete, 2/3 reviewers approved"
        inputState="feedback"
        feedbackPreview="Security reviewer flagged token storage"
        status="running"
        activity={[
          { text: 'Security review in progress', type: 'thinking', elapsed: '5m' },
          { text: 'Performance review passed', type: 'tool', elapsed: '15m' },
        ]}
        onStop={() => {}}
      />
    </div>
  ),
};

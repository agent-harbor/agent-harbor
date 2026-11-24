/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SessionCardView.
 *
 * These stories render SessionCardView directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the session card.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SessionCardView } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import type { SessionCardViewProps } from '@agent-harbor/webui-shared/viewmodel/session-card-vm';
import {
  formatSessionDate,
  getRepoName,
  shouldShowActivity,
  truncatePrompt,
} from '@agent-harbor/webui-shared/viewmodel/session-card-vm';

// =============================================================================
// Helper to build view props from a minimal description
// =============================================================================

/**
 * Creates a complete SessionCardViewProps object from partial overrides.
 *
 * The View component (SessionCardView) receives the sessionStatus enum and
 * maps it to the shared status ring (ProgressDot, progressDotTone).
 */
const createViewProps = (overrides?: Partial<SessionCardViewProps>): SessionCardViewProps => {
  const sessionId = overrides?.sessionId ?? 'test-session-1';
  const sessionStatus = overrides?.sessionStatus ?? 'running';
  const prompt = overrides?.prompt ?? 'Implement new authentication feature with OAuth2 support';
  const repoUrl = 'https://github.com/example/project.git';
  const createdAtIso = overrides?.createdAtIso ?? '2026-01-26T10:00:00Z';

  return {
    sessionId,
    prompt,
    truncatedPrompt: overrides?.truncatedPrompt ?? truncatePrompt(prompt),
    detailHref: `/tasks/${sessionId}`,
    sessionStatus,
    repoName: overrides?.repoName ?? getRepoName(repoUrl),
    branch: overrides?.branch ?? 'main',
    agentType: overrides?.agentType ?? 'claude-code',
    agentVersion: overrides?.agentVersion ?? 'v1.0.0',
    createdAtIso,
    createdAtFormatted: overrides?.createdAtFormatted ?? formatSessionDate(createdAtIso),
    accountAffinity: overrides?.accountAffinity,
    showActivity: overrides?.showActivity ?? shouldShowActivity(sessionStatus),
    activityLines: overrides?.activityLines ?? ['', '', ''],
    canStop: overrides?.canStop ?? false,
    canCancel: overrides?.canCancel ?? false,
    isSelected: overrides?.isSelected ?? false,
    onSelect: overrides?.onSelect ?? (() => {}),
    onStop: overrides?.onStop ?? (() => {}),
    onCancel: overrides?.onCancel ?? (() => {}),
  };
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/SessionCard',
  component: SessionCardView,
  decorators: [
    (Story: () => any) => (
      <div class="w-96 p-4">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
  },
} satisfies Meta<typeof SessionCardView>;

type Story = StoryObj<typeof SessionCardView>;

// =============================================================================
// Stories (17 variants)
// =============================================================================

/**
 * Active session with no activity rows (empty state).
 * Represents a session that just started with no events yet.
 */
export const ActiveWithZeroActivityRows: Story = {
  args: createViewProps({
    sessionStatus: 'running',
    activityLines: ['', '', ''],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Active session with 1 activity row.
 * Shows a thinking event.
 */
export const ActiveWithOneActivityRow: Story = {
  args: createViewProps({
    sessionStatus: 'running',
    activityLines: ['', '', 'Thoughts: Analyzing the codebase structure'],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Active session with 2 activity rows.
 * Shows thinking followed by tool usage.
 */
export const ActiveWithTwoActivityRows: Story = {
  args: createViewProps({
    sessionStatus: 'running',
    activityLines: ['', 'Thoughts: Need to search for authentication code', 'Tool usage: grep'],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Active session with 3 activity rows (full).
 * Shows thinking, tool usage, and file edit.
 */
export const ActiveWithThreeActivityRows: Story = {
  args: createViewProps({
    sessionStatus: 'running',
    activityLines: [
      'Thoughts: Found the authentication module',
      'Tool usage: read',
      'File edits: src/auth/oauth2.ts (+25 -3)',
    ],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Active session with completed tool (with output).
 * Shows tool that has finished executing with output.
 */
export const ActiveWithCompletedTool: Story = {
  args: createViewProps({
    prompt: 'Search for TODO comments',
    sessionStatus: 'running',
    activityLines: [
      'Thoughts: Searching codebase',
      'Tool usage: grep: Found 12 TODO comments',
      'File edits: docs/todos.md (+12 -0)',
    ],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Queued session.
 * Session waiting in queue, not yet started.
 */
export const QueuedSession: Story = {
  args: createViewProps({
    prompt: 'Update documentation for API endpoints',
    sessionStatus: 'queued',
    activityLines: ['', '', ''],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Paused session.
 * Session that has been paused mid-execution.
 */
export const PausedSession: Story = {
  args: createViewProps({
    prompt: 'Refactor database queries',
    sessionStatus: 'paused',
    activityLines: ['', 'Thoughts: Analyzing current query patterns', 'Tool usage: grep'],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Completed session.
 * Session that finished successfully (compact view, no activity).
 */
export const CompletedSession: Story = {
  args: createViewProps({
    prompt: 'Fix TypeScript compilation errors',
    sessionStatus: 'completed',
    // Activity not shown for completed status
    showActivity: false,
    activityLines: ['', '', ''],
    changeSummary: '3 files (+42 -18)',
  }),
};

/**
 * Failed session.
 * Session that encountered an error.
 */
export const FailedSession: Story = {
  args: createViewProps({
    prompt: 'Deploy to production environment',
    sessionStatus: 'failed',
    showActivity: false,
    activityLines: ['', '', ''],
    changeSummary: '1 file (+5 -2)',
  }),
};

/**
 * Long prompt that gets truncated.
 * Shows how the UI handles very long prompts.
 */
export const LongPromptTruncated: Story = {
  args: createViewProps({
    prompt:
      'Implement a comprehensive authentication system with OAuth2, JWT tokens, refresh token rotation, rate limiting, brute force protection, and integration with multiple identity providers',
    sessionStatus: 'running',
    activityLines: ['', '', 'Thoughts: Planning authentication architecture'],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Session with long file path.
 * Tests UI handling of long file paths in activity.
 */
export const SessionWithLongFilePath: Story = {
  args: createViewProps({
    prompt: 'Update deeply nested component',
    sessionStatus: 'running',
    activityLines: [
      'Thoughts: Located the component',
      'Tool usage: read',
      'File edits: src/features/authentication/components/forms/LoginForm.tsx (+10 -5)',
    ],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Session on feature branch.
 * Shows session working on a feature branch.
 */
export const SessionOnFeatureBranch: Story = {
  args: createViewProps({
    repoName: 'product',
    branch: 'feature/oauth-integration',
    sessionStatus: 'running',
    activityLines: ['', '', 'Thoughts: Working on feature branch'],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Multiple thinking events.
 * Shows session with multiple consecutive thinking events.
 */
export const MultipleThinkingEvents: Story = {
  args: createViewProps({
    prompt: 'Architect new microservice',
    sessionStatus: 'running',
    activityLines: [
      'Thoughts: Analyzing existing services',
      'Thoughts: Designing API contracts',
      'Thoughts: Planning database schema',
    ],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Multiple file edits.
 * Shows session that has edited multiple files.
 */
export const MultipleFileEdits: Story = {
  args: createViewProps({
    prompt: 'Refactor component hierarchy',
    sessionStatus: 'running',
    activityLines: [
      'File edits: src/components/Header.tsx (+15 -3)',
      'File edits: src/components/Footer.tsx (+8 -2)',
      'File edits: src/components/Layout.tsx (+22 -10)',
    ],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Session with mixed activity types.
 * Demonstrates a realistic flow with different activity types.
 */
export const MixedActivityTypes: Story = {
  args: createViewProps({
    prompt: 'Add logging to API endpoints',
    sessionStatus: 'running',
    activityLines: [
      'Tool usage: grep: Found 5 API endpoints',
      'Thoughts: Adding structured logging',
      'File edits: src/api/routes.ts (+35 -5)',
    ],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Stopping session.
 * Session that is in the process of stopping.
 */
export const StoppingSession: Story = {
  args: createViewProps({
    prompt: 'Long running operation',
    sessionStatus: 'stopping',
    activityLines: ['', '', 'Thoughts: Processing data...'],
  }),
};

/**
 * Session with provisioning status.
 * Shows session in provisioning state.
 */
export const ProvisioningSession: Story = {
  args: createViewProps({
    prompt: 'Initialize new development environment',
    sessionStatus: 'provisioning',
    activityLines: ['', '', ''],
    canStop: true,
    canCancel: true,
  }),
};

/**
 * Cancelled session.
 * Session that was cancelled before completion.
 */
export const CancelledSession: Story = {
  args: createViewProps({
    prompt: 'Large refactoring task',
    sessionStatus: 'cancelled',
    showActivity: false,
    activityLines: ['', '', ''],
    changeSummary: '7 files (+120 -45)',
  }),
};

/**
 * `RAR6`: a session bound to an account shows it, with the accounts its
 * repository policy permits as a tooltip.
 */
export const BoundToAnAccount: Story = {
  args: createViewProps({
    sessionStatus: 'running',
    accountAffinity: {
      associatedAccount: 'company-a-primary',
      effectiveAllowedAccounts: ['company-a-primary', 'company-a-backup'],
    },
  }),
};

/**
 * `RAR6`: a session waiting out a 5-hour provider limit after switching
 * account shows the countdown and where it switched from.
 *
 * `resetAtMs` is relative to render time so the story always shows a live
 * countdown rather than a fixed instant that would read `0s` forever.
 */
export const WaitingOutARateLimitAfterASwitch: Story = {
  args: createViewProps({
    sessionStatus: 'running',
    accountAffinity: {
      associatedAccount: 'company-a-backup',
      effectiveAllowedAccounts: ['company-a-primary', 'company-a-backup'],
      accountLineage: [
        { account: 'company-a-primary', reason: 'launch', atMs: Date.now() - 600_000 },
        { account: 'company-a-backup', reason: 'rate-limit', atMs: Date.now() },
      ],
      rateLimitWait: {
        account: 'company-a-primary',
        resetAtMs: Date.now() + 480_000,
        remainingSeconds: 480,
      },
    },
  }),
};

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SessionCard } from './SessionCard';
import type { Session } from '~/lib/api';
import { SessionProvider } from '../../../contexts/SessionContext';
import { DraftProvider } from '../../../contexts/DraftContext';
import { FocusProvider } from '../../../contexts/FocusContext';

// Create a base session object that can be customized per story
const createBaseSession = (overrides?: Partial<Session>): Session => ({
  id: 'test-session-1',
  status: 'running',
  createdAt: '2026-01-26T10:00:00Z',
  prompt: 'Implement new authentication feature with OAuth2 support',
  repo: {
    mode: 'git',
    url: 'https://github.com/example/project.git',
    branch: 'main',
  },
  runtime: {
    type: 'local',
  },
  agent: {
    type: 'claude-code',
    version: 'v1.0.0',
  },
  links: {
    self: '',
    events: '',
    logs: '',
  },
  recent_events: [],
  ...overrides,
});

/**
 * Decorator that wraps stories with required context providers
 * This prevents SSE subscriptions and provides mock data
 */
const WithContexts = (Story: () => any) => {
  return (
    <div class="w-96 p-4">
      <SessionProvider>
        <DraftProvider>
          <FocusProvider>
            <Story />
          </FocusProvider>
        </DraftProvider>
      </SessionProvider>
    </div>
  );
};

export default {
  title: 'Components/SessionCard',
  component: SessionCard,
  decorators: [WithContexts],
  parameters: {
    layout: 'centered',
  },
} satisfies Meta<typeof SessionCard>;

type Story = StoryObj<typeof SessionCard>;

/**
 * Active session with no activity rows (empty state)
 * This represents a session that just started with no events yet.
 */
export const ActiveWithZeroActivityRows: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      recent_events: [],
    }),
  },
};

/**
 * Active session with 1 activity row
 * Shows a thinking event.
 */
export const ActiveWithOneActivityRow: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      recent_events: [{ thought: 'Analyzing the codebase structure' } as any],
    }),
  },
};

/**
 * Active session with 2 activity rows
 * Shows thinking followed by tool usage.
 */
export const ActiveWithTwoActivityRows: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      recent_events: [
        { thought: 'Need to search for authentication code' } as any,
        { tool_name: 'grep' } as any,
      ],
    }),
  },
};

/**
 * Active session with 3 activity rows (full)
 * Shows thinking, tool usage, and file edit.
 */
export const ActiveWithThreeActivityRows: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      recent_events: [
        { thought: 'Found the authentication module' } as any,
        { tool_name: 'read' } as any,
        { file_path: 'src/auth/oauth2.ts', lines_added: 25, lines_removed: 3 } as any,
      ],
    }),
  },
};

/**
 * Active session with completed tool (with output)
 * Shows tool that has finished executing with output.
 */
export const ActiveWithCompletedTool: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      prompt: 'Search for TODO comments',
      recent_events: [
        { thought: 'Searching codebase' } as any,
        { tool_name: 'grep', tool_output: 'Found 12 TODO comments' } as any,
        { file_path: 'docs/todos.md', lines_added: 12, lines_removed: 0 } as any,
      ],
    }),
  },
};

/**
 * Queued session
 * Session waiting in queue, not yet started.
 */
export const QueuedSession: Story = {
  args: {
    session: createBaseSession({
      status: 'queued',
      prompt: 'Update documentation for API endpoints',
      recent_events: [],
    }),
  },
};

/**
 * Paused session
 * Session that has been paused mid-execution.
 */
export const PausedSession: Story = {
  args: {
    session: createBaseSession({
      status: 'paused',
      prompt: 'Refactor database queries',
      recent_events: [
        { thought: 'Analyzing current query patterns' } as any,
        { tool_name: 'grep' } as any,
      ],
    }),
  },
};

/**
 * Completed session
 * Session that finished successfully (compact view, no activity).
 */
export const CompletedSession: Story = {
  args: {
    session: createBaseSession({
      status: 'completed',
      prompt: 'Fix TypeScript compilation errors',
      recent_events: [
        { thought: 'Fixed all type errors' } as any,
        { file_path: 'src/types.ts', lines_added: 15, lines_removed: 8 } as any,
      ],
    }),
  },
};

/**
 * Failed session
 * Session that encountered an error.
 */
export const FailedSession: Story = {
  args: {
    session: createBaseSession({
      status: 'failed',
      prompt: 'Deploy to production environment',
      recent_events: [
        { thought: 'Starting deployment process' } as any,
        { tool_name: 'bash' } as any,
      ],
    }),
  },
};

/**
 * Long prompt that gets truncated
 * Shows how the UI handles very long prompts.
 */
export const LongPromptTruncated: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      prompt:
        'Implement a comprehensive authentication system with OAuth2, JWT tokens, refresh token rotation, rate limiting, brute force protection, and integration with multiple identity providers',
      recent_events: [{ thought: 'Planning authentication architecture' } as any],
    }),
  },
};

/**
 * Session with long file path
 * Tests UI handling of long file paths in activity.
 */
export const SessionWithLongFilePath: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      prompt: 'Update deeply nested component',
      recent_events: [
        { thought: 'Located the component' } as any,
        { tool_name: 'read' } as any,
        {
          file_path: 'src/features/authentication/components/forms/LoginForm.tsx',
          lines_added: 10,
          lines_removed: 5,
        } as any,
      ],
    }),
  },
};

/**
 * Session on feature branch
 * Shows session working on a feature branch.
 */
export const SessionOnFeatureBranch: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      repo: {
        mode: 'git',
        url: 'https://github.com/company/product.git',
        branch: 'feature/oauth-integration',
      },
      recent_events: [{ thought: 'Working on feature branch' } as any],
    }),
  },
};

/**
 * Multiple thinking events
 * Shows session with multiple consecutive thinking events.
 */
export const MultipleThinkingEvents: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      prompt: 'Architect new microservice',
      recent_events: [
        { thought: 'Analyzing existing services' } as any,
        { thought: 'Designing API contracts' } as any,
        { thought: 'Planning database schema' } as any,
      ],
    }),
  },
};

/**
 * Multiple file edits
 * Shows session that has edited multiple files.
 */
export const MultipleFileEdits: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      prompt: 'Refactor component hierarchy',
      recent_events: [
        { file_path: 'src/components/Header.tsx', lines_added: 15, lines_removed: 3 } as any,
        { file_path: 'src/components/Footer.tsx', lines_added: 8, lines_removed: 2 } as any,
        { file_path: 'src/components/Layout.tsx', lines_added: 22, lines_removed: 10 } as any,
      ],
    }),
  },
};

/**
 * Session with mixed activity types
 * Demonstrates a realistic flow with different activity types.
 */
export const MixedActivityTypes: Story = {
  args: {
    session: createBaseSession({
      status: 'running',
      prompt: 'Add logging to API endpoints',
      recent_events: [
        { tool_name: 'grep', tool_output: 'Found 5 API endpoints' } as any,
        { thought: 'Adding structured logging' } as any,
        { file_path: 'src/api/routes.ts', lines_added: 35, lines_removed: 5 } as any,
      ],
    }),
  },
};

/**
 * Stopping session
 * Session that is in the process of stopping.
 */
export const StoppingSession: Story = {
  args: {
    session: createBaseSession({
      status: 'stopping',
      prompt: 'Long running operation',
      recent_events: [{ thought: 'Processing data...' } as any],
    }),
  },
};

/**
 * Session with provisioning status
 * Shows session in provisioning state.
 */
export const ProvisioningSession: Story = {
  args: {
    session: createBaseSession({
      status: 'provisioning',
      prompt: 'Initialize new development environment',
      recent_events: [],
    }),
  },
};

/**
 * Cancelled session
 * Session that was cancelled before completion.
 */
export const CancelledSession: Story = {
  args: {
    session: createBaseSession({
      status: 'cancelled',
      prompt: 'Large refactoring task',
      recent_events: [{ thought: 'Starting refactoring' } as any, { tool_name: 'grep' } as any],
    }),
  },
};

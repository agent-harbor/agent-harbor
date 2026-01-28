/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for AgentActivityView.
 *
 * These stories render AgentActivityView directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the agent activity panel.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { AgentActivityView } from './AgentActivityView';
import {
  AgentActivityVM,
  type AgentActivityViewProps,
  type AgentEvent,
} from '../../viewmodel/agent-activity-vm';

// =============================================================================
// Helper to build view props from events
// =============================================================================

/**
 * Creates a complete AgentActivityViewProps object from an array of events.
 *
 * Uses the AgentActivityVM to compute derived fields, so the stories
 * match real rendering behavior exactly.
 */
const createViewProps = (events: AgentEvent[], maxVisibleRows?: number): AgentActivityViewProps => {
  const vm = new AgentActivityVM({
    events,
    ...(maxVisibleRows !== undefined && { maxVisibleRows }),
  });
  return vm.viewProps;
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/AgentActivity',
  component: AgentActivityView,
  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] border border-gray-200 bg-white">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
  },
} satisfies Meta<typeof AgentActivityView>;

type Story = StoryObj<typeof AgentActivityView>;

// =============================================================================
// Stories (8 variants)
// =============================================================================

/**
 * Empty activity panel -- no events have been emitted yet.
 * The panel shows the heading but no rows.
 */
export const EmptyActivity: Story = {
  args: createViewProps([]),
};

/**
 * Single thinking event.
 * Displays a thought bubble icon with the agent's reasoning text.
 */
export const SingleThinkingEvent: Story = {
  args: createViewProps([
    {
      timestamp: '10:23:15',
      type: 'thinking',
      content: 'Analyzing the codebase structure and understanding the project requirements',
    },
  ]),
};

/**
 * Single tool execution event.
 * Displays a wrench icon, the tool description, and a monospace output line.
 */
export const SingleToolExecutionEvent: Story = {
  args: createViewProps([
    {
      timestamp: '10:23:45',
      type: 'tool',
      content: 'Running cargo check to validate current code',
      lastLine: 'Finished dev [unoptimized + debuginfo] target(s) in 2.34s',
    },
  ]),
};

/**
 * Single file edit event.
 * Displays a notepad icon with the file modification summary.
 */
export const SingleFileEditEvent: Story = {
  args: createViewProps([
    {
      timestamp: '10:24:12',
      type: 'file_edit',
      content: 'Modified src/main.rs (+5 -2)',
    },
  ]),
};

/**
 * Mixed activity types -- thinking, tool execution, and file edit.
 * Demonstrates a realistic flow with all three event types interleaved.
 */
export const MixedActivityTypes: Story = {
  args: createViewProps([
    {
      timestamp: '10:23:15',
      type: 'thinking',
      content: 'Analyzing the codebase structure and understanding the project requirements',
    },
    {
      timestamp: '10:23:45',
      type: 'tool',
      content: 'Running cargo check to validate current code',
      lastLine: 'Finished dev [unoptimized + debuginfo] target(s) in 2.34s',
    },
    {
      timestamp: '10:24:12',
      type: 'file_edit',
      content: 'Modified src/main.rs (+5 -2)',
    },
    {
      timestamp: '10:24:30',
      type: 'thinking',
      content: 'Considering how to implement the new feature based on the existing patterns',
    },
    {
      timestamp: '10:25:01',
      type: 'tool',
      content: 'Running tests to ensure no regressions',
      lastLine: 'running 5 tests\\n...\\n5 passed, 0 failed',
    },
  ]),
};

/**
 * Activity with overflow -- many rows exceeding the visible limit.
 * Uses a low maxVisibleRows to demonstrate the overflow indicator.
 */
export const ActivityWithOverflow: Story = {
  args: createViewProps(
    [
      { timestamp: '10:00:01', type: 'thinking', content: 'Starting analysis...' },
      {
        timestamp: '10:00:15',
        type: 'tool',
        content: 'Running grep search',
        lastLine: 'Found 42 matches',
      },
      { timestamp: '10:00:30', type: 'file_edit', content: 'Modified src/config.rs (+3 -1)' },
      { timestamp: '10:01:00', type: 'thinking', content: 'Evaluating search results' },
      {
        timestamp: '10:01:15',
        type: 'tool',
        content: 'Reading file contents',
        lastLine: '150 lines read',
      },
      { timestamp: '10:01:30', type: 'file_edit', content: 'Modified src/lib.rs (+12 -0)' },
      { timestamp: '10:02:00', type: 'thinking', content: 'Planning next changes' },
      {
        timestamp: '10:02:15',
        type: 'tool',
        content: 'Running cargo test',
        lastLine: '10 passed, 0 failed',
      },
    ],
    3, // maxVisibleRows = 3; shows overflow for the first 5 hidden events
  ),
};

/**
 * Activity with a completed tool that has output.
 * The tool event includes lastLine showing the execution result.
 */
export const CompletedToolWithOutput: Story = {
  args: createViewProps([
    {
      timestamp: '10:23:15',
      type: 'thinking',
      content: 'Need to verify the test suite passes before making changes',
    },
    {
      timestamp: '10:23:45',
      type: 'tool',
      content: 'Running full test suite with cargo test --all',
      lastLine: 'test result: ok. 47 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out',
    },
    {
      timestamp: '10:24:30',
      type: 'file_edit',
      content: 'Modified tests/integration_test.rs (+67 -0)',
    },
  ]),
};

/**
 * Activity with long content -- text that may overflow the container width.
 * Tests how the UI handles verbose event descriptions.
 */
export const LongContent: Story = {
  args: createViewProps([
    {
      timestamp: '10:23:15',
      type: 'thinking',
      content:
        'Performing a comprehensive analysis of the entire repository structure to understand the dependency graph, identify circular dependencies, evaluate test coverage across all modules, and determine the optimal refactoring strategy for the authentication subsystem',
    },
    {
      timestamp: '10:24:00',
      type: 'tool',
      content:
        'Executing deep search across all source files for authentication-related patterns including OAuth2, JWT, session management, and CSRF token handling',
      lastLine:
        'Search complete: found 156 matches across 23 files in src/auth/, src/middleware/, src/handlers/, and tests/auth/',
    },
    {
      timestamp: '10:25:30',
      type: 'file_edit',
      content:
        'Modified src/features/authentication/components/forms/LoginForm.tsx (+125 -47) - Refactored to use new OAuth2 provider',
    },
  ]),
};

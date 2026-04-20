/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for TaskDiffSummary.
 *
 * Demonstrates the compact diff stat bar in various scenarios:
 * small diff, large diff, no changes, and untracked-only.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { TaskDiffSummary } from './TaskDiffSummary';
import type { TaskDiffResponse } from '../../lib/api';

// =============================================================================
// Helper to build mock data
// =============================================================================

function makeDiffResponse(overrides: Partial<TaskDiffResponse>): TaskDiffResponse {
  return {
    taskId: 'story-task',
    workspacePath: '/workspace',
    diff: '',
    stat: '',
    filesChanged: 0,
    linesAdded: 0,
    linesRemoved: 0,
    untrackedFiles: [],
    ...overrides,
  };
}

// =============================================================================
// Standalone story wrappers
// =============================================================================

const SmallDiffStory = () => (
  <div class="max-w-lg">
    <TaskDiffSummary
      data={makeDiffResponse({
        filesChanged: 2,
        linesAdded: 15,
        linesRemoved: 8,
        stat: ' src/main.rs | 10 ++++----\n src/lib.rs  | 13 ++++++---\n 2 files changed, 15 insertions(+), 8 deletions(-)',
      })}
    />
  </div>
);

const LargeDiffStory = () => (
  <div class="max-w-lg">
    <TaskDiffSummary
      data={makeDiffResponse({
        filesChanged: 23,
        linesAdded: 4200,
        linesRemoved: 1850,
        stat: ' 23 files changed, 4200 insertions(+), 1850 deletions(-)',
      })}
    />
  </div>
);

const NoChangesStory = () => (
  <div class="max-w-lg">
    <TaskDiffSummary
      data={makeDiffResponse({
        filesChanged: 0,
        linesAdded: 0,
        linesRemoved: 0,
      })}
    />
  </div>
);

const UntrackedOnlyStory = () => (
  <div class="max-w-lg">
    <TaskDiffSummary
      data={makeDiffResponse({
        filesChanged: 0,
        linesAdded: 0,
        linesRemoved: 0,
        untrackedFiles: ['new-file.txt', 'docs/README.md', 'scripts/setup.sh'],
      })}
    />
  </div>
);

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/TaskDetails/TaskDiffSummary',
  component: TaskDiffSummary,
} satisfies Meta<typeof TaskDiffSummary>;

type Story = StoryObj<typeof TaskDiffSummary>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Small diff: 2 files with modest line changes.
 */
export const SmallDiff: Story = {
  render: SmallDiffStory,
};

/**
 * Large diff: 20+ files with thousands of line changes.
 */
export const LargeDiff: Story = {
  render: LargeDiffStory,
};

/**
 * No changes: 0 files, 0 lines added/removed. The bar is hidden.
 */
export const NoChanges: Story = {
  render: NoChangesStory,
};

/**
 * Untracked files only: no tracked changes but untracked files exist.
 * The bar is hidden since there are no tracked changes.
 */
export const UntrackedOnly: Story = {
  render: UntrackedOnlyStory,
};

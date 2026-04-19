/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for RanCard.
 *
 * These stories render RanCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the command execution card.
 *
 * States covered:
 * - Success (exit code 0)
 * - Failure (non-zero exit code)
 * - Running (command in progress)
 * - Pipeline (multi-stage command execution)
 * - With output
 * - With stderr lines
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { RanCard, type PipelineStage } from './RanCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/RanCard',
  component: RanCard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page">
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
} satisfies Meta<typeof RanCard>;

type Story = StoryObj<typeof RanCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Successful command execution.
 * Exit code 0 with green checkmark indicator.
 */
export const Success: Story = {
  args: {
    command: 'cargo build --release',
    exitCode: 0,
    timestamp: '10:23:45',
    output:
      'Compiling project v0.1.0 (/workspace/project)\n    Finished release [optimized] target(s) in 45.32s',
  },
};

/**
 * Failed command execution.
 * Non-zero exit code with red X indicator.
 */
export const Failure: Story = {
  args: {
    command: 'cargo test --all',
    exitCode: 1,
    timestamp: '10:24:30',
    output:
      'running 15 tests\ntest tests::unit_test_1 ... ok\ntest tests::unit_test_2 ... FAILED\n\nfailures:\n    tests::unit_test_2\n\ntest result: FAILED. 14 passed; 1 failed; 0 ignored',
  },
};

/**
 * Command currently running.
 * Shows animated pulse indicator and stop button.
 */
export const Running: Story = {
  args: {
    command: 'npm run build:production',
    isRunning: true,
    timestamp: '10:25:00',
    output:
      'Building for production...\n[1/4] Resolving dependencies...\n[2/4] Fetching packages...\n[3/4] Compiling modules...',
    onStop: () => console.log('Stop clicked'),
  },
};

/**
 * Pipeline execution with multiple stages.
 * Shows per-segment status with pipe separator visualization.
 */
export const Pipeline: Story = {
  args: {
    command: 'cat file.txt | grep "error" | wc -l',
    exitCode: 0,
    timestamp: '10:26:15',
    output: '42',
    pipelineStages: [
      { command: 'cat file.txt', exitCode: 0, outputBytes: 15360, skipped: false },
      { command: 'grep "error"', exitCode: 0, outputBytes: 2048, skipped: false },
      { command: 'wc -l', exitCode: 0, outputBytes: 3, skipped: false },
    ] satisfies PipelineStage[],
  },
};

/**
 * Pipeline with partial failure.
 * Shows failed stage in red and skipped stages in gray.
 */
export const PipelineFailure: Story = {
  args: {
    command: 'cat missing.txt | grep "error" | wc -l',
    exitCode: 1,
    timestamp: '10:27:00',
    output: 'error: cat: missing.txt: No such file or directory',
    pipelineStages: [
      { command: 'cat missing.txt', exitCode: 1, outputBytes: 0, skipped: false },
      { command: 'grep "error"', exitCode: null, outputBytes: 0, skipped: true },
      { command: 'wc -l', exitCode: null, outputBytes: 0, skipped: true },
    ] satisfies PipelineStage[],
  },
};

/**
 * Pipeline with stage still running.
 * Shows running stage with animated indicator.
 */
export const PipelineRunning: Story = {
  args: {
    command: 'find . -name "*.ts" | xargs grep "TODO" | sort',
    isRunning: true,
    timestamp: '10:28:30',
    pipelineStages: [
      { command: 'find . -name "*.ts"', exitCode: 0, outputBytes: 4096, skipped: false },
      { command: 'xargs grep "TODO"', exitCode: null, outputBytes: 0, skipped: false },
      { command: 'sort', exitCode: null, outputBytes: 0, skipped: false },
    ] satisfies PipelineStage[],
    onStop: () => console.log('Stop clicked'),
  },
};

/**
 * Command with stderr output.
 * Shows error lines with red gutter indicator.
 */
export const WithStderr: Story = {
  args: {
    command: 'npm install',
    exitCode: 0,
    timestamp: '10:29:00',
    output:
      'added 1254 packages in 23.4s\nwarn: deprecated package-a@1.0.0\nwarn: deprecated package-b@2.0.0\nerror: ENOENT: no such file or directory (non-fatal)\n176 packages are looking for funding',
  },
};

/**
 * Command with long output.
 * Shows collapsed output with expand button.
 */
export const LongOutput: Story = {
  args: {
    command: 'git log --oneline -n 20',
    exitCode: 0,
    timestamp: '10:30:15',
    output: Array.from(
      { length: 20 },
      (_, i) =>
        `${String(i + 1).padStart(7, '0')}a Fix: Update component styling (commit ${i + 1})`,
    ).join('\n'),
  },
};

/**
 * Command with complex syntax highlighting.
 * Shows flag highlighting, quoted strings, and paths.
 */
export const ComplexCommand: Story = {
  args: {
    command:
      'rsync -avz --exclude="node_modules" --exclude=".git" /source/path/ user@server:/dest/path/',
    exitCode: 0,
    timestamp: '10:31:00',
    output:
      'sending incremental file list\n./\nfile1.txt\nfile2.txt\nsent 1,234 bytes  received 123 bytes\ntotal size is 12,345  speedup is 9.87',
  },
};

/**
 * Dimmed card state.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    command: 'echo "This command was run before the fork point"',
    exitCode: 0,
    timestamp: '10:00:00',
    output: 'This command was run before the fork point',
    isDimmed: true,
  },
};

/**
 * Command without output.
 * Minimal display showing just the command and exit code.
 */
export const NoOutput: Story = {
  args: {
    command: 'mkdir -p ./new-directory',
    exitCode: 0,
    timestamp: '10:32:00',
  },
};

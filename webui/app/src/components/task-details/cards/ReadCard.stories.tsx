/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ReadCard.
 *
 * These stories render ReadCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the file read card.
 *
 * States covered:
 * - Single file read
 * - Multiple files read
 * - File with specific line range
 * - Various file types (different colors)
 * - Dimmed state
 * - Empty state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ReadCard, type ReadFileEntry } from './ReadCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/ReadCard',
  component: ReadCard,
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-gray-950">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
    backgrounds: {
      default: 'dark',
      values: [{ name: 'dark', value: '#030712' }],
    },
  },
} satisfies Meta<typeof ReadCard>;

type Story = StoryObj<typeof ReadCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single file read.
 * Basic file read showing full file content.
 */
export const SingleFile: Story = {
  args: {
    files: [
      { path: 'src/components/Button.tsx' },
    ] satisfies ReadFileEntry[],
    timestamp: '10:23:15',
  },
};

/**
 * Single file with line range.
 * Shows specific lines read from a file.
 */
export const WithLineRange: Story = {
  args: {
    files: [
      { path: 'src/utils/helpers.ts', startLine: 45, endLine: 89 },
    ] satisfies ReadFileEntry[],
    timestamp: '10:24:00',
  },
};

/**
 * Single line read.
 * Shows single line specification.
 */
export const SingleLine: Story = {
  args: {
    files: [
      { path: 'config/settings.json', startLine: 42, endLine: 42 },
    ] satisfies ReadFileEntry[],
    timestamp: '10:24:30',
  },
};

/**
 * Open-ended range.
 * Shows "from line X" format.
 */
export const FromLineRange: Story = {
  args: {
    files: [
      { path: 'src/main.rs', startLine: 100 },
    ] satisfies ReadFileEntry[],
    timestamp: '10:25:00',
  },
};

/**
 * Multiple files read.
 * Shows list of files with summary count.
 */
export const MultipleFiles: Story = {
  args: {
    files: [
      { path: 'src/components/Header.tsx' },
      { path: 'src/components/Footer.tsx' },
      { path: 'src/styles/global.css' },
    ] satisfies ReadFileEntry[],
    timestamp: '10:25:30',
  },
};

/**
 * Multiple files with mixed ranges.
 * Some files read fully, others with specific ranges.
 */
export const MultipleFilesWithRanges: Story = {
  args: {
    files: [
      { path: 'src/services/api.ts', startLine: 1, endLine: 50 },
      { path: 'src/services/auth.ts' },
      { path: 'src/types/index.ts', startLine: 20, endLine: 45 },
      { path: 'package.json' },
    ] satisfies ReadFileEntry[],
    timestamp: '10:26:00',
  },
};

/**
 * Various file types.
 * Demonstrates syntax-based color coding for different file extensions.
 */
export const VariousFileTypes: Story = {
  args: {
    files: [
      { path: 'src/app.tsx' },           // Blue (TypeScript)
      { path: 'scripts/build.js' },      // Yellow (JavaScript)
      { path: 'src/lib.rs' },            // Orange (Rust)
      { path: 'tools/analyze.py' },      // Green (Python)
      { path: 'config.yaml' },           // Pink (YAML)
      { path: 'Cargo.toml' },            // Orange (TOML)
      { path: 'README.md' },             // Gray (Markdown)
      { path: 'index.html' },            // Red (HTML)
      { path: 'styles.css' },            // Purple (CSS)
      { path: 'main.go' },               // Cyan (Go)
    ] satisfies ReadFileEntry[],
    timestamp: '10:27:00',
  },
};

/**
 * Long file path.
 * Tests truncation behavior for deeply nested paths.
 */
export const LongFilePath: Story = {
  args: {
    files: [
      { path: 'packages/frontend/src/features/authentication/components/forms/LoginForm.tsx', startLine: 1, endLine: 150 },
      { path: 'packages/backend/src/modules/users/controllers/UserController.ts', startLine: 25, endLine: 80 },
    ] satisfies ReadFileEntry[],
    timestamp: '10:28:00',
  },
};

/**
 * Dimmed read card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    files: [
      { path: 'src/old-file.ts' },
    ] satisfies ReadFileEntry[],
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Empty state.
 * No files read (edge case).
 */
export const Empty: Story = {
  args: {
    files: [],
    timestamp: '10:29:00',
  },
};

/**
 * Many files read.
 * Tests scrolling/overflow behavior with many files.
 */
export const ManyFiles: Story = {
  args: {
    files: Array.from({ length: 10 }, (_, i) => ({
      path: `src/components/Component${i + 1}.tsx`,
      startLine: i * 10 + 1,
      endLine: i * 10 + 50,
    })) satisfies ReadFileEntry[],
    timestamp: '10:30:00',
  },
};

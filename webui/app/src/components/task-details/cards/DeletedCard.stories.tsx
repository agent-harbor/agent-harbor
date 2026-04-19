/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for DeletedCard.
 *
 * These stories render DeletedCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the file deletion card.
 *
 * States covered:
 * - Single file deleted
 * - Multiple files deleted
 * - Various file types
 * - Long file paths
 * - Dimmed state
 * - Empty state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { DeletedCard } from './DeletedCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/DeletedCard',
  component: DeletedCard,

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
} satisfies Meta<typeof DeletedCard>;

type Story = StoryObj<typeof DeletedCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single file deleted.
 * Shows file with trash icon and strikethrough styling.
 */
export const SingleFile: Story = {
  args: {
    files: ['src/deprecated/OldComponent.tsx'],
    timestamp: '10:23:15',
  },
};

/**
 * Multiple files deleted.
 * Shows list with warning banner and count summary.
 */
export const MultipleFiles: Story = {
  args: {
    files: [
      'src/deprecated/LegacyAuth.ts',
      'src/deprecated/OldUtils.ts',
      'src/deprecated/DeprecatedHelper.ts',
    ],
    timestamp: '10:24:00',
  },
};

/**
 * Many files deleted.
 * Large batch deletion with multiple file types.
 */
export const ManyFiles: Story = {
  args: {
    files: [
      'src/old/component1.tsx',
      'src/old/component2.tsx',
      'src/old/component3.tsx',
      'src/old/component4.tsx',
      'src/old/component5.tsx',
      'tests/old/component1.test.ts',
      'tests/old/component2.test.ts',
      'docs/deprecated/README.md',
    ],
    timestamp: '10:25:00',
  },
};

/**
 * Various file types deleted.
 * Shows different file extensions with consistent styling.
 */
export const VariousFileTypes: Story = {
  args: {
    files: [
      'src/legacy.ts',
      'config/old-config.yaml',
      'scripts/deprecated.py',
      'docs/outdated.md',
      'styles/old-theme.css',
    ],
    timestamp: '10:26:00',
  },
};

/**
 * Long file paths.
 * Tests truncation with deeply nested directories.
 */
export const LongFilePaths: Story = {
  args: {
    files: [
      'packages/frontend/src/features/deprecated/authentication/components/LegacyLoginForm.tsx',
      'packages/backend/src/modules/legacy/controllers/OldUserController.ts',
    ],
    timestamp: '10:27:00',
  },
};

/**
 * Single file in root.
 * File without directory path.
 */
export const RootFile: Story = {
  args: {
    files: ['deprecated.config.js'],
    timestamp: '10:28:00',
  },
};

/**
 * Configuration files deleted.
 * Common config file patterns.
 */
export const ConfigFiles: Story = {
  args: {
    files: ['.env.old', '.eslintrc.deprecated', 'tsconfig.backup.json', 'webpack.old.config.js'],
    timestamp: '10:29:00',
  },
};

/**
 * Test files cleanup.
 * Batch deletion of test files.
 */
export const TestFilesCleanup: Story = {
  args: {
    files: [
      'tests/unit/old-auth.test.ts',
      'tests/unit/legacy-api.test.ts',
      'tests/integration/deprecated-flow.test.ts',
      '__mocks__/old-mock.ts',
      '__snapshots__/outdated.snap',
    ],
    timestamp: '10:30:00',
  },
};

/**
 * Dimmed deleted card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    files: ['src/very-old-file.ts'],
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Empty state.
 * No files deleted (edge case).
 */
export const Empty: Story = {
  args: {
    files: [],
    timestamp: '10:31:00',
  },
};

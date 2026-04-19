/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for EditedCard.
 *
 * These stories render EditedCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the file edit card.
 *
 * States covered:
 * - Single file edit with additions only
 * - Single file edit with deletions only
 * - Single file edit with both additions and deletions
 * - Multiple files edited
 * - With diff preview
 * - No changes (edge case)
 * - Dimmed state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { EditedCard, type EditedFileEntry } from './EditedCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/EditedCard',
  component: EditedCard,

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
} satisfies Meta<typeof EditedCard>;

type Story = StoryObj<typeof EditedCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single file with additions only.
 * Shows green +N indicator.
 */
export const AdditionsOnly: Story = {
  args: {
    files: [
      { path: 'src/components/NewFeature.tsx', linesAdded: 45, linesRemoved: 0 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:23:15',
  },
};

/**
 * Single file with deletions only.
 * Shows red -N indicator.
 */
export const DeletionsOnly: Story = {
  args: {
    files: [
      { path: 'src/deprecated/OldComponent.tsx', linesAdded: 0, linesRemoved: 128 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:24:00',
  },
};

/**
 * Single file with both additions and deletions.
 * Shows combined diff summary.
 */
export const MixedChanges: Story = {
  args: {
    files: [
      { path: 'src/services/api.ts', linesAdded: 23, linesRemoved: 15 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:24:30',
  },
};

/**
 * Multiple files edited.
 * Shows list with total summary at top.
 */
export const MultipleFiles: Story = {
  args: {
    files: [
      { path: 'src/components/Header.tsx', linesAdded: 12, linesRemoved: 5 },
      { path: 'src/components/Footer.tsx', linesAdded: 8, linesRemoved: 3 },
      { path: 'src/styles/theme.ts', linesAdded: 45, linesRemoved: 20 },
      { path: 'package.json', linesAdded: 2, linesRemoved: 1 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:25:00',
  },
};

/**
 * With diff preview.
 * Shows expandable inline diff content.
 */
export const WithDiffPreview: Story = {
  args: {
    files: [
      {
        path: 'src/utils/helpers.ts',
        linesAdded: 8,
        linesRemoved: 3,
        diffPreview: `@@ -10,7 +10,12 @@
 export function formatDate(date: Date): string {
-  return date.toISOString();
+  return date.toLocaleDateString('en-US', {
+    year: 'numeric',
+    month: 'long',
+    day: 'numeric',
+  });
 }

+export function formatTime(date: Date): string {
+  return date.toLocaleTimeString('en-US');
+}`,
      },
    ] satisfies EditedFileEntry[],
    timestamp: '10:26:00',
  },
};

/**
 * Multiple files with diff previews.
 * Each file can be expanded independently.
 */
export const MultipleWithDiffs: Story = {
  args: {
    files: [
      {
        path: 'src/components/Button.tsx',
        linesAdded: 5,
        linesRemoved: 2,
        diffPreview: `@@ -15,6 +15,9 @@
 const Button = ({ children, onClick }) => {
-  return <button onClick={onClick}>{children}</button>;
+  return (
+    <button className="btn-primary" onClick={onClick}>
+      {children}
+    </button>
+  );
 };`,
      },
      {
        path: 'src/styles/buttons.css',
        linesAdded: 12,
        linesRemoved: 0,
        diffPreview: `@@ -0,0 +1,12 @@
+.btn-primary {
+  background: #00fff7;
+  color: #030712;
+  padding: 0.5rem 1rem;
+  border-radius: 0.375rem;
+  border: none;
+  cursor: pointer;
+  transition: opacity 0.2s;
+}
+
+.btn-primary:hover {
+  opacity: 0.9;
+}`,
      },
    ] satisfies EditedFileEntry[],
    timestamp: '10:27:00',
  },
};

/**
 * Large diff summary.
 * Many lines changed across multiple files.
 */
export const LargeDiff: Story = {
  args: {
    files: [
      { path: 'src/features/auth/AuthProvider.tsx', linesAdded: 234, linesRemoved: 156 },
      { path: 'src/features/auth/hooks/useAuth.ts', linesAdded: 89, linesRemoved: 67 },
      { path: 'src/features/auth/types.ts', linesAdded: 45, linesRemoved: 12 },
      { path: 'src/features/auth/utils.ts', linesAdded: 123, linesRemoved: 89 },
      { path: 'tests/auth.test.ts', linesAdded: 178, linesRemoved: 43 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:28:00',
  },
};

/**
 * Various file types.
 * Demonstrates color coding by file extension.
 */
export const VariousFileTypes: Story = {
  args: {
    files: [
      { path: 'src/main.rs', linesAdded: 50, linesRemoved: 20 },
      { path: 'scripts/deploy.py', linesAdded: 30, linesRemoved: 10 },
      { path: 'config.yaml', linesAdded: 5, linesRemoved: 2 },
      { path: 'Makefile', linesAdded: 15, linesRemoved: 8 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:29:00',
  },
};

/**
 * No changes made.
 * Edge case showing "(no changes)" indicator.
 */
export const NoChanges: Story = {
  args: {
    files: [
      { path: 'src/constants.ts', linesAdded: 0, linesRemoved: 0 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:30:00',
  },
};

/**
 * Dimmed edited card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    files: [
      { path: 'src/old-changes.ts', linesAdded: 10, linesRemoved: 5 },
    ] satisfies EditedFileEntry[],
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Empty state.
 * No files edited (edge case).
 */
export const Empty: Story = {
  args: {
    files: [],
    timestamp: '10:31:00',
  },
};

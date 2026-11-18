/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's Files view as one component (restores the diff sidebar of
 * the former Pages story): a sticky header with the task title and a
 * "● running" marker, a clickable "N files changed +X −Y ▾" summary opening
 * the list of changed files with a "Pin file list" toggle, and a continuous
 * unified diff of every file (FileDiff, Shiki highlighting).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import { mockFileDiffs, mockModifiedFiles, mockSession } from '../../stories/fixtures/task-details';
import { ChangedFilesPanel, type ChangedFilesPanelProps } from './ChangedFilesPanel';

const meta = {
  title: 'Changes/Files panel',
  component: ChangedFilesPanel,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ChangedFilesPanel>;

export default meta;
type Story = StoryObj<typeof meta>;

function panel(width: number, extra: Partial<ChangedFilesPanelProps> = {}): JSX.Element {
  return (
    <div class="flex h-screen bg-surface-page">
      <div class="flex h-full min-h-0 flex-col border-l border-bdr" style={{ width: `${width}px` }}>
        <ChangedFilesPanel
          scroll
          class="min-h-0 flex-1"
          title={mockSession.prompt}
          status="running"
          files={mockModifiedFiles}
          diffFor={path => mockFileDiffs[path] ?? ''}
          onComment={async (selection, comment) => console.log('comment', selection, comment)}
          commentDestination="in the task's conversation"
          {...extra}
        />
      </div>
    </div>
  );
}

/** The task page's right column (640px). */
export const TaskFiles: Story = { render: () => panel(640) };

/** The summary clicked: the popup list of changed files. */
export const FileListOpen: Story = { render: () => panel(640, { initialListOpen: true }) };

/** The list pinned in a narrow column: ModifiedFiles (search, filter) above the diffs. */
export const PinnedNarrow: Story = { render: () => panel(420, { initialPinned: true }) };

/** Widened to the full width with the list pinned: the list beside the diffs. */
export const PinnedFull: Story = { render: () => panel(1400, { initialPinned: true }) };

/** The full width unpinned: the diffs two abreast. */
export const Full: Story = { render: () => panel(1400) };

/** A diff line range selected, its comment for the Manager being written. */
export const RangeCommentOpen: Story = {
  render: () =>
    panel(640, {
      initialComment: {
        quote: '+    const refreshed = await refreshToken(existing.refreshToken, config);',
        where: { path: 'src/auth/oauth2.ts', lines: { from: 16, to: 18 } },
        comment: 'Rotate the refresh token here too, not only on the full auth path.',
      },
    }),
};

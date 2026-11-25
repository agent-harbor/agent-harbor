/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ModifiedFiles.
 *
 * ModifiedFiles is a controlled component that displays a searchable,
 * filterable list of changed files with status badges and line counts.
 * Each story manages its own search/filter state via createSignal.
 */

import type { Meta } from 'storybook-solidjs-vite';
import { createSignal } from 'solid-js';

import { ModifiedFiles } from '@agent-harbor/webui-shared/components/task-details/ModifiedFiles';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';

const mockFiles: ModifiedFile[] = [
  { id: '1', path: 'src/auth/oauth2.ts', status: 'modified', linesAdded: 25, linesRemoved: 3 },
  { id: '2', path: 'src/config.ts', status: 'modified', linesAdded: 5, linesRemoved: 1 },
  { id: '3', path: 'tests/auth.test.ts', status: 'added', linesAdded: 120, linesRemoved: 0 },
  { id: '4', path: 'src/legacy/old-auth.ts', status: 'deleted', linesAdded: 0, linesRemoved: 85 },
  { id: '5', path: 'src/types/auth.d.ts', status: 'added', linesAdded: 30, linesRemoved: 0 },
  { id: '6', path: 'package.json', status: 'modified', linesAdded: 2, linesRemoved: 1 },
];

const manyFiles: ModifiedFile[] = [
  ...mockFiles,
  {
    id: '7',
    path: 'src/middleware/rate-limit.ts',
    status: 'modified',
    linesAdded: 18,
    linesRemoved: 7,
  },
  { id: '8', path: 'src/utils/crypto.ts', status: 'added', linesAdded: 45, linesRemoved: 0 },
  {
    id: '9',
    path: 'src/routes/api/v2/sessions.ts',
    status: 'modified',
    linesAdded: 62,
    linesRemoved: 14,
  },
  {
    id: '10',
    path: 'src/routes/api/v2/users.ts',
    status: 'modified',
    linesAdded: 8,
    linesRemoved: 3,
  },
  {
    id: '11',
    path: 'src/db/migrations/003-add-roles.sql',
    status: 'added',
    linesAdded: 34,
    linesRemoved: 0,
  },
  { id: '12', path: 'src/db/schema.ts', status: 'modified', linesAdded: 12, linesRemoved: 2 },
  {
    id: '13',
    path: 'src/legacy/old-session-handler.ts',
    status: 'deleted',
    linesAdded: 0,
    linesRemoved: 142,
  },
  { id: '14', path: 'tsconfig.json', status: 'modified', linesAdded: 1, linesRemoved: 1 },
  { id: '15', path: '.env.example', status: 'modified', linesAdded: 3, linesRemoved: 0 },
  { id: '16', path: 'src/types/session.d.ts', status: 'added', linesAdded: 22, linesRemoved: 0 },
  {
    id: '17',
    path: 'tests/middleware/rate-limit.test.ts',
    status: 'added',
    linesAdded: 88,
    linesRemoved: 0,
  },
];

/** Helper that filters files by search query and status. */
function filterFiles(files: ModifiedFile[], query: string, status: string): ModifiedFile[] {
  return files.filter(f => {
    const matchesQuery = query === '' || f.path.toLowerCase().includes(query.toLowerCase());
    const matchesStatus = status === 'all' || f.status === status;
    return matchesQuery && matchesStatus;
  });
}

export default {
  title: 'Components/TaskDetails/ModifiedFiles',
  component: ModifiedFiles,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="w-[420px] bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof ModifiedFiles>;

/** Default view with several files in different statuses. */
export const Default = () => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');

  return (
    <ModifiedFiles
      files={filterFiles(mockFiles, searchQuery(), statusFilter())}
      searchQuery={searchQuery()}
      onSearchChange={setSearchQuery}
      statusFilter={statusFilter()}
      onStatusFilterChange={setStatusFilter}
      onFileSelect={file => console.log('Selected:', file.path)}
    />
  );
};

/** Search field pre-filled with "auth" to show filtering by path. */
export const WithSearch = () => {
  const [searchQuery, setSearchQuery] = createSignal('auth');
  const [statusFilter, setStatusFilter] = createSignal('all');

  return (
    <ModifiedFiles
      files={filterFiles(mockFiles, searchQuery(), statusFilter())}
      searchQuery={searchQuery()}
      onSearchChange={setSearchQuery}
      statusFilter={statusFilter()}
      onStatusFilterChange={setStatusFilter}
      onFileSelect={file => console.log('Selected:', file.path)}
    />
  );
};

/** Status filter set to "added" to show only newly added files. */
export const StatusFiltered = () => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('added');

  return (
    <ModifiedFiles
      files={filterFiles(mockFiles, searchQuery(), statusFilter())}
      searchQuery={searchQuery()}
      onSearchChange={setSearchQuery}
      statusFilter={statusFilter()}
      onStatusFilterChange={setStatusFilter}
      onFileSelect={file => console.log('Selected:', file.path)}
    />
  );
};

/** No files match the current filters, showing the empty state message. */
export const EmptyState = () => {
  const [searchQuery, setSearchQuery] = createSignal('nonexistent-file');
  const [statusFilter, setStatusFilter] = createSignal('all');

  return (
    <ModifiedFiles
      files={filterFiles(mockFiles, searchQuery(), statusFilter())}
      searchQuery={searchQuery()}
      onSearchChange={setSearchQuery}
      statusFilter={statusFilter()}
      onStatusFilterChange={setStatusFilter}
      onFileSelect={file => console.log('Selected:', file.path)}
    />
  );
};

/** 17 files to demonstrate scrolling behavior in the file list. */
export const ManyFiles = () => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');

  return (
    <ModifiedFiles
      files={filterFiles(manyFiles, searchQuery(), statusFilter())}
      searchQuery={searchQuery()}
      onSearchChange={setSearchQuery}
      statusFilter={statusFilter()}
      onStatusFilterChange={setStatusFilter}
      onFileSelect={file => console.log('Selected:', file.path)}
    />
  );
};

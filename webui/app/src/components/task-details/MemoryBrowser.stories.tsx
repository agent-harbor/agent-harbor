/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for MemoryBrowser.
 *
 * Demonstrates the agent memory browser panel with file listing,
 * type filtering, search, and content viewing.
 *
 * States covered:
 * - WithFiles: 8 memory files across all types
 * - Empty: no memory files
 * - SearchResults: filtered view
 * - SingleFileOpen: file selected, content shown
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { MemoryFile, MemoryFileContent } from '@agent-harbor/rest-client';
import { MemoryBrowser } from './MemoryBrowser';

// =============================================================================
// Fixtures
// =============================================================================

const codingPreferences: MemoryFile = {
  path: 'preferences.md',
  name: 'coding-preferences.md',
  type: 'preference',
  size: 284,
  lastModified: '2026-04-10T14:30:00Z',
};

const commPreferences: MemoryFile = {
  path: 'communication-preferences.md',
  name: 'communication-preferences.md',
  type: 'preference',
  size: 512,
  lastModified: '2026-04-08T09:15:00Z',
};

const authDecision: MemoryFile = {
  path: 'decisions.md',
  name: 'auth-architecture-decision.md',
  type: 'decision',
  size: 1843,
  lastModified: '2026-04-05T16:00:00Z',
};

const dbDecision: MemoryFile = {
  path: 'db-decision.md',
  name: 'database-selection.md',
  type: 'decision',
  size: 965,
  lastModified: '2026-03-28T11:00:00Z',
};

const releaseProcedure: MemoryFile = {
  path: 'procedures.md',
  name: 'release-procedure.md',
  type: 'procedure',
  size: 734,
  lastModified: '2026-04-12T10:00:00Z',
};

const authEpisode: MemoryFile = {
  path: 'episodes/2026-03-15-auth-refactor.md',
  name: '2026-03-15-auth-refactor.md',
  type: 'episode',
  size: 2105,
  lastModified: '2026-03-15T18:45:00Z',
};

const searchEpisode: MemoryFile = {
  path: 'episodes/2026-03-17-search-integration.md',
  name: '2026-03-17-search-integration.md',
  type: 'episode',
  size: 1456,
  lastModified: '2026-03-17T15:30:00Z',
};

const projectContext: MemoryFile = {
  path: 'project-context.md',
  name: 'project-context.md',
  type: 'context',
  size: 3280,
  lastModified: '2026-04-14T08:00:00Z',
};

const allFiles: MemoryFile[] = [
  codingPreferences,
  commPreferences,
  authDecision,
  dbDecision,
  releaseProcedure,
  authEpisode,
  searchEpisode,
  projectContext,
];

const codingPreferencesContent: MemoryFileContent = {
  ...codingPreferences,
  content: `---
type: preference
last_updated: 2026-04-10
---

# Coding Preferences

- Prefer TypeScript over JavaScript for all new code.
- Use Vitest for unit tests, Playwright for E2E.
- 4-space indentation in all files.
- Prefer named exports over default exports.
- Use \`const\` assertions for literal types.
- Commit messages: one line, imperative mood, no trailing period.
`,
};

const _authDecisionContent: MemoryFileContent = {
  ...authDecision,
  content: `---
type: decision
last_updated: 2026-04-05
---

# Authentication Architecture Decision

## Context

We needed to select a password hashing algorithm for the user authentication system.
The options considered were bcrypt, scrypt, and Argon2id.

## Decision

Chose **Argon2id** over bcrypt for password hashing based on OWASP 2024 guidelines.

## Rationale

- Argon2id is the recommended algorithm per OWASP Password Storage Cheat Sheet (2024).
- It provides resistance against both GPU-based and side-channel attacks.
- The \`argon2\` crate is well-maintained and audited.
- Memory-hard design makes brute-force attacks significantly more expensive.

## Parameters

- Memory: 64 MiB
- Iterations: 3
- Parallelism: 4

## Consequences

- Slightly higher memory usage during login compared to bcrypt.
- Requires updating the auth module to use the \`argon2\` crate instead of \`bcrypt\`.
`,
};

const _releaseProcedureContent: MemoryFileContent = {
  ...releaseProcedure,
  content: `---
type: procedure
last_updated: 2026-04-12
---

# Release Procedure

1. Run the full test suite: \`just test-all\`
2. Update CHANGELOG.md with the new version and changes.
3. Bump version in Cargo.toml and package.json files.
4. Create a git tag: \`git tag v<version>\`
5. Push the tag: \`git push origin v<version>\`
6. CI will automatically build and publish the release.
7. Verify the release artifacts on GitHub Releases.
8. Post release announcement in #engineering Slack channel.
`,
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/TaskDetails/MemoryBrowser',
  component: MemoryBrowser,

  decorators: [
    (Story: () => any) => (
      <div class="h-[600px] w-full bg-surface-page rounded-xl border border-default overflow-hidden">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'padded',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof MemoryBrowser>;

type Story = StoryObj<typeof MemoryBrowser>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Memory browser with 8 files across all types.
 * No file is selected; the content viewer shows the placeholder.
 */
export const WithFiles: Story = {
  args: {
    files: allFiles,
    onSelectFile: file => console.log('Selected:', file.name),
  },
};

/**
 * No memory files exist yet.
 * Shows an empty state message.
 */
export const Empty: Story = {
  args: {
    files: [],
  },
};

/**
 * Files filtered to show only "auth" matches.
 * Demonstrates the search functionality.
 */
export const SearchResults: Story = {
  args: {
    files: allFiles.filter(f => f.name.includes('auth')),
    onSelectFile: file => console.log('Selected:', file.name),
  },
};

/**
 * A file is selected and its content is displayed in the viewer.
 * Shows the coding preferences file with markdown content.
 */
export const SingleFileOpen: Story = {
  args: {
    files: allFiles,
    selectedFile: codingPreferencesContent,
    onSelectFile: file => console.log('Selected:', file.name),
  },
};

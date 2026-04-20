/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for GlobalSearchPanel.
 *
 * Demonstrates the full-screen overlay search panel with
 * real-time results grouped by type, keyboard navigation,
 * and various states.
 *
 * States covered:
 * - Empty: search panel open, no query
 * - WithResults: "authentication" query showing mixed results
 * - NoResults: query with no matches
 * - Loading: search in progress
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { SearchResult } from '@agent-harbor/rest-client';
import { GlobalSearchPanel } from './GlobalSearchPanel';

// =============================================================================
// Fixtures
// =============================================================================

const authResults: SearchResult[] = [
  {
    type: 'spec',
    title: 'WebUI-PRD.md',
    path: 'specs/Public/WebUI-PRD.md',
    snippet: 'OAuth2 sign-in flow with PKCE for single-page applications',
    score: 0.95,
  },
  {
    type: 'spec',
    title: 'Auth-System.md',
    path: 'specs/Public/Auth-System.md',
    snippet: 'JWT access tokens with refresh token rotation for session management',
    score: 0.88,
  },
  {
    type: 'milestone',
    title: 'M1 — User Authentication Backend',
    path: 'specs/Public/WebUI-PRD.status.org',
    snippet: 'User authentication backend implementation (completed)',
    score: 0.82,
  },
  {
    type: 'milestone',
    title: 'M5 — Team Management',
    path: 'specs/Public/WebUI-PRD.status.org',
    snippet: 'Role-based access control with admin, operator, viewer roles',
    score: 0.65,
  },
  {
    type: 'memory',
    title: 'auth-architecture-decision.md',
    path: '.ah/memory/decisions.md',
    snippet: 'Chose Argon2id over bcrypt for password hashing based on OWASP 2024 guidelines',
    score: 0.91,
  },
  {
    type: 'memory',
    title: '2026-03-15-auth-refactor.md',
    path: '.ah/memory/episodes/2026-03-15-auth-refactor.md',
    snippet:
      'Refactored the authentication module to use Argon2id. Key challenge: backward-compatible schema migration',
    score: 0.74,
  },
  {
    type: 'code_doc',
    title: 'ah-auth crate documentation',
    path: 'crates/ah-auth/README.md',
    snippet: 'Authentication and authorization middleware for the Agent Harbor REST API',
    score: 0.71,
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Layout/GlobalSearchPanel',
  component: GlobalSearchPanel,

  parameters: {
    layout: 'fullscreen',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof GlobalSearchPanel>;

type Story = StoryObj<typeof GlobalSearchPanel>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Search panel open with no query entered.
 * Shows the placeholder text prompting the user to type.
 */
export const Empty: Story = {
  args: {
    isOpen: true,
    results: [],
    query: '',
    onClose: () => console.log('Close'),
    onQueryChange: q => console.log('Query:', q),
  },
};

/**
 * Search for "authentication" showing results across specs,
 * milestones, memory, and code docs.
 */
export const WithResults: Story = {
  args: {
    isOpen: true,
    results: authResults,
    query: 'authentication',
    onClose: () => console.log('Close'),
    onQueryChange: q => console.log('Query:', q),
    onSelectResult: r => console.log('Selected:', r.title),
  },
};

/**
 * Query with no matching results.
 * Shows the "no results" message.
 */
export const NoResults: Story = {
  args: {
    isOpen: true,
    results: [],
    query: 'xyznonexistent',
    onClose: () => console.log('Close'),
    onQueryChange: q => console.log('Query:', q),
  },
};

/**
 * Search in progress.
 * Shows the loading spinner next to the search input.
 */
export const Loading: Story = {
  args: {
    isOpen: true,
    results: [],
    query: 'authentication',
    isLoading: true,
    onClose: () => console.log('Close'),
    onQueryChange: q => console.log('Query:', q),
  },
};

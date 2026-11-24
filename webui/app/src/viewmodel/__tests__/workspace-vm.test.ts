/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Workspace ViewModel Tests
 *
 * Pure unit tests for workspace-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { Workspace } from '@agent-harbor/rest-client';
import {
  formatRepoCount,
  getWorkspaceInitials,
  sortWorkspaces,
  validateWorkspaceName,
} from '@agent-harbor/webui-shared/viewmodel/workspace-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createWorkspace(overrides: Partial<Workspace> = {}): Workspace {
  return {
    id: 'ws-1',
    name: 'Test Workspace',
    slug: 'test-workspace',
    repoCount: 3,
    createdAt: '2026-04-10T10:00:00Z',
    isDefault: false,
    ...overrides,
  };
}

// =============================================================================
// formatRepoCount
// =============================================================================

describe('formatRepoCount', () => {
  it('returns singular form for count of 1', () => {
    expect(formatRepoCount(1)).toBe('1 repository');
  });

  it('returns plural form for count of 0', () => {
    expect(formatRepoCount(0)).toBe('0 repositories');
  });

  it('returns plural form for count greater than 1', () => {
    expect(formatRepoCount(3)).toBe('3 repositories');
  });

  it('returns plural form for large counts', () => {
    expect(formatRepoCount(42)).toBe('42 repositories');
  });
});

// =============================================================================
// getWorkspaceInitials
// =============================================================================

describe('getWorkspaceInitials', () => {
  it('returns first letters of first two words', () => {
    expect(getWorkspaceInitials('My Workspace')).toBe('MW');
  });

  it('returns initials from multi-word name', () => {
    expect(getWorkspaceInitials('Agent Harbor')).toBe('AH');
  });

  it('takes only first two words for names with three or more words', () => {
    expect(getWorkspaceInitials('Open Source Projects')).toBe('OS');
  });

  it('returns first two characters of a single word', () => {
    expect(getWorkspaceInitials('Monorepo')).toBe('MO');
  });

  it('returns uppercase regardless of input case', () => {
    expect(getWorkspaceInitials('client projects')).toBe('CP');
  });

  it('handles single character name', () => {
    expect(getWorkspaceInitials('X')).toBe('X');
  });

  it('returns empty string for empty input', () => {
    expect(getWorkspaceInitials('')).toBe('');
  });

  it('returns empty string for whitespace-only input', () => {
    expect(getWorkspaceInitials('   ')).toBe('');
  });

  it('trims leading/trailing whitespace', () => {
    expect(getWorkspaceInitials('  Agent Harbor  ')).toBe('AH');
  });
});

// =============================================================================
// sortWorkspaces
// =============================================================================

describe('sortWorkspaces', () => {
  it('puts default workspace first', () => {
    const workspaces = [
      createWorkspace({ id: 'ws-2', name: 'Beta', isDefault: false }),
      createWorkspace({ id: 'ws-1', name: 'Alpha', isDefault: true }),
    ];

    const sorted = sortWorkspaces(workspaces);
    expect(sorted[0]!.name).toBe('Alpha');
    expect(sorted[0]!.isDefault).toBe(true);
  });

  it('sorts non-default workspaces alphabetically', () => {
    const workspaces = [
      createWorkspace({ id: 'ws-3', name: 'Zebra', isDefault: false }),
      createWorkspace({ id: 'ws-1', name: 'Alpha', isDefault: true }),
      createWorkspace({ id: 'ws-2', name: 'Middle', isDefault: false }),
    ];

    const sorted = sortWorkspaces(workspaces);
    expect(sorted.map(w => w.name)).toEqual(['Alpha', 'Middle', 'Zebra']);
  });

  it('does not mutate the original array', () => {
    const workspaces = [
      createWorkspace({ id: 'ws-2', name: 'Beta' }),
      createWorkspace({ id: 'ws-1', name: 'Alpha' }),
    ];
    const original = [...workspaces];

    sortWorkspaces(workspaces);
    expect(workspaces).toEqual(original);
  });

  it('handles empty array', () => {
    expect(sortWorkspaces([])).toEqual([]);
  });

  it('handles single workspace', () => {
    const workspaces = [createWorkspace({ name: 'Solo' })];
    const sorted = sortWorkspaces(workspaces);
    expect(sorted).toHaveLength(1);
    expect(sorted[0]!.name).toBe('Solo');
  });

  it('sorts case-insensitively', () => {
    const workspaces = [
      createWorkspace({ id: 'ws-2', name: 'beta' }),
      createWorkspace({ id: 'ws-1', name: 'Alpha' }),
    ];

    const sorted = sortWorkspaces(workspaces);
    expect(sorted[0]!.name).toBe('Alpha');
    expect(sorted[1]!.name).toBe('beta');
  });
});

// =============================================================================
// validateWorkspaceName
// =============================================================================

describe('validateWorkspaceName', () => {
  it('returns null for a valid name', () => {
    expect(validateWorkspaceName('My Workspace')).toBeNull();
  });

  it('returns null for a name with exactly 2 characters', () => {
    expect(validateWorkspaceName('AB')).toBeNull();
  });

  it('returns null for a name with exactly 50 characters', () => {
    expect(validateWorkspaceName('a'.repeat(50))).toBeNull();
  });

  it('returns error for empty string', () => {
    expect(validateWorkspaceName('')).toBe('Workspace name is required');
  });

  it('returns error for whitespace-only string', () => {
    expect(validateWorkspaceName('   ')).toBe('Workspace name is required');
  });

  it('returns error for single character name', () => {
    expect(validateWorkspaceName('A')).toBe('Workspace name must be at least 2 characters');
  });

  it('returns error for name exceeding 50 characters', () => {
    expect(validateWorkspaceName('a'.repeat(51))).toBe(
      'Workspace name must be at most 50 characters',
    );
  });

  it('trims whitespace before validating length', () => {
    // "  A  " trims to "A" which is 1 character
    expect(validateWorkspaceName('  A  ')).toBe('Workspace name must be at least 2 characters');
  });

  it('trims whitespace so padded valid name passes', () => {
    expect(validateWorkspaceName('  Valid Name  ')).toBeNull();
  });
});

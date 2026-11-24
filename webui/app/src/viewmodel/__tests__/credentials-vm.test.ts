/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Credentials ViewModel Tests
 *
 * Pure unit tests for credentials-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { Credential } from '@agent-harbor/rest-client';
import {
  getCredentialStatusColor,
  getCredentialStatusLabel,
  getAgentTypeIcon,
  formatCredentialAge,
  groupByAgentType,
} from '@agent-harbor/webui-shared/viewmodel/credentials-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createCredential(overrides: Partial<Credential> = {}): Credential {
  return {
    id: 'cred-1',
    agentType: 'Claude Code',
    accountLabel: 'work@anthropic.com',
    status: 'active',
    createdAt: '2026-04-01T10:00:00Z',
    ...overrides,
  };
}

// =============================================================================
// getCredentialStatusColor
// =============================================================================

describe('getCredentialStatusColor', () => {
  it('returns color for active', () => {
    expect(getCredentialStatusColor('active')).toBe('green');
  });

  it('returns color for expired', () => {
    expect(getCredentialStatusColor('expired')).toBe('amber');
  });

  it('returns color for invalid', () => {
    expect(getCredentialStatusColor('invalid')).toBe('red');
  });
});

// =============================================================================
// getCredentialStatusLabel
// =============================================================================

describe('getCredentialStatusLabel', () => {
  it('returns label for active', () => {
    expect(getCredentialStatusLabel('active')).toBe('Active');
  });

  it('returns label for expired', () => {
    expect(getCredentialStatusLabel('expired')).toBe('Expired');
  });

  it('returns label for invalid', () => {
    expect(getCredentialStatusLabel('invalid')).toBe('Invalid');
  });
});

// =============================================================================
// getAgentTypeIcon
// =============================================================================

describe('getAgentTypeIcon', () => {
  it('returns icon for Claude Code', () => {
    expect(getAgentTypeIcon('Claude Code')).toBe('bot');
  });

  it('returns icon for GitHub Copilot', () => {
    expect(getAgentTypeIcon('GitHub Copilot')).toBe('github');
  });

  it('returns icon for Codex', () => {
    expect(getAgentTypeIcon('Codex')).toBe('cpu');
  });

  it('returns icon for Gemini', () => {
    expect(getAgentTypeIcon('Gemini')).toBe('sparkles');
  });

  it('returns generic icon for unknown agent', () => {
    expect(getAgentTypeIcon('Custom Agent')).toBe('key');
  });

  it('is case-insensitive', () => {
    expect(getAgentTypeIcon('claude code')).toBe('bot');
    expect(getAgentTypeIcon('GITHUB COPILOT')).toBe('github');
  });
});

// =============================================================================
// formatCredentialAge
// =============================================================================

describe('formatCredentialAge', () => {
  const now = new Date('2026-04-16T12:00:00Z');

  it('returns "Today" for less than 1 day', () => {
    expect(formatCredentialAge('2026-04-16T06:00:00Z', now)).toBe('Today');
  });

  it('returns days ago for less than 7 days', () => {
    expect(formatCredentialAge('2026-04-14T12:00:00Z', now)).toBe('2d ago');
  });

  it('returns weeks ago for less than 30 days', () => {
    expect(formatCredentialAge('2026-04-02T12:00:00Z', now)).toBe('2w ago');
  });

  it('returns months ago for less than 365 days', () => {
    expect(formatCredentialAge('2026-01-16T12:00:00Z', now)).toBe('3mo ago');
  });

  it('returns years ago for 365+ days', () => {
    expect(formatCredentialAge('2025-01-16T12:00:00Z', now)).toBe('1y ago');
  });

  it('returns "1d ago" for exactly 1 day', () => {
    expect(formatCredentialAge('2026-04-15T12:00:00Z', now)).toBe('1d ago');
  });
});

// =============================================================================
// groupByAgentType
// =============================================================================

describe('groupByAgentType', () => {
  it('groups credentials by agent type', () => {
    const credentials = [
      createCredential({ id: '1', agentType: 'Claude Code' }),
      createCredential({ id: '2', agentType: 'GitHub Copilot' }),
      createCredential({ id: '3', agentType: 'Claude Code' }),
      createCredential({ id: '4', agentType: 'Gemini' }),
    ];

    const groups = groupByAgentType(credentials);
    expect(groups['Claude Code']).toHaveLength(2);
    expect(groups['GitHub Copilot']).toHaveLength(1);
    expect(groups['Gemini']).toHaveLength(1);
  });

  it('returns empty object for empty input', () => {
    expect(groupByAgentType([])).toEqual({});
  });

  it('preserves order within groups', () => {
    const credentials = [
      createCredential({ id: 'b', agentType: 'Claude Code', accountLabel: 'b@test.com' }),
      createCredential({ id: 'a', agentType: 'Claude Code', accountLabel: 'a@test.com' }),
    ];

    const groups = groupByAgentType(credentials);
    expect(groups['Claude Code']![0]!.id).toBe('b');
    expect(groups['Claude Code']![1]!.id).toBe('a');
  });
});

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Browser Profiles ViewModel Tests
 *
 * Pure unit tests for browser-profiles-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { BrowserProfile } from '@agent-harbor/rest-client';
import {
  getAgentIcon,
  getAgentLabel,
  getProfileStatusColor,
  getProfileStatusLabel,
  formatProfilePath,
  groupByAgent,
  sortProfiles,
} from '../browser-profiles-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createProfile(overrides: Partial<BrowserProfile> = {}): BrowserProfile {
  return {
    id: 'profile-1',
    name: 'Default',
    agent: 'claude',
    directory: '/home/user/.config/agent-harbor/profiles/claude-default',
    status: 'authenticated',
    loginUrl: 'https://claude.ai/login',
    ...overrides,
  };
}

// =============================================================================
// getAgentIcon
// =============================================================================

describe('getAgentIcon', () => {
  it('returns icon for chatgpt', () => {
    expect(getAgentIcon('chatgpt')).toBe('cpu');
  });

  it('returns icon for claude', () => {
    expect(getAgentIcon('claude')).toBe('bot');
  });

  it('returns icon for gemini', () => {
    expect(getAgentIcon('gemini')).toBe('sparkles');
  });

  it('returns icon for grok', () => {
    expect(getAgentIcon('grok')).toBe('zap');
  });

  it('returns icon for custom', () => {
    expect(getAgentIcon('custom')).toBe('globe');
  });
});

// =============================================================================
// getAgentLabel
// =============================================================================

describe('getAgentLabel', () => {
  it('returns label for chatgpt', () => {
    expect(getAgentLabel('chatgpt')).toBe('ChatGPT');
  });

  it('returns label for claude', () => {
    expect(getAgentLabel('claude')).toBe('Claude');
  });

  it('returns label for gemini', () => {
    expect(getAgentLabel('gemini')).toBe('Gemini');
  });

  it('returns label for grok', () => {
    expect(getAgentLabel('grok')).toBe('Grok');
  });

  it('returns label for custom', () => {
    expect(getAgentLabel('custom')).toBe('Custom');
  });
});

// =============================================================================
// getProfileStatusColor
// =============================================================================

describe('getProfileStatusColor', () => {
  it('returns green for authenticated', () => {
    expect(getProfileStatusColor('authenticated')).toBe('green');
  });

  it('returns amber for expired', () => {
    expect(getProfileStatusColor('expired')).toBe('amber');
  });

  it('returns red for unauthenticated', () => {
    expect(getProfileStatusColor('unauthenticated')).toBe('red');
  });

  it('returns gray for unknown', () => {
    expect(getProfileStatusColor('unknown')).toBe('gray');
  });
});

// =============================================================================
// getProfileStatusLabel
// =============================================================================

describe('getProfileStatusLabel', () => {
  it('returns label for authenticated', () => {
    expect(getProfileStatusLabel('authenticated')).toBe('Authenticated');
  });

  it('returns label for expired', () => {
    expect(getProfileStatusLabel('expired')).toBe('Expired');
  });

  it('returns label for unauthenticated', () => {
    expect(getProfileStatusLabel('unauthenticated')).toBe('Unauthenticated');
  });

  it('returns label for unknown', () => {
    expect(getProfileStatusLabel('unknown')).toBe('Unknown');
  });
});

// =============================================================================
// formatProfilePath
// =============================================================================

describe('formatProfilePath', () => {
  it('returns short paths unchanged', () => {
    expect(formatProfilePath('/home/user/profiles/test')).toBe('/home/user/profiles/test');
  });

  it('truncates long paths with ellipsis', () => {
    const longPath = '/home/user/.config/agent-harbor/browser-profiles/claude-work-account-primary';
    const result = formatProfilePath(longPath);
    expect(result).toContain('...');
    expect(result.length).toBeLessThan(longPath.length);
  });

  it('returns empty string for empty input', () => {
    expect(formatProfilePath('')).toBe('');
  });

  it('handles Windows-style paths', () => {
    const path = 'C:\\Users\\zahary\\AppData\\profiles\\short';
    const result = formatProfilePath(path);
    expect(result).toBeTruthy();
  });

  it('preserves the profile name portion', () => {
    const result = formatProfilePath(
      '/very/long/path/that/exceeds/the/maximum/length/threshold/profile-name',
    );
    expect(result).toContain('profile-name');
  });
});

// =============================================================================
// groupByAgent
// =============================================================================

describe('groupByAgent', () => {
  it('groups profiles by agent type', () => {
    const profiles = [
      createProfile({ id: '1', agent: 'claude' }),
      createProfile({ id: '2', agent: 'chatgpt' }),
      createProfile({ id: '3', agent: 'claude' }),
      createProfile({ id: '4', agent: 'gemini' }),
    ];

    const groups = groupByAgent(profiles);
    expect(groups['claude']).toHaveLength(2);
    expect(groups['chatgpt']).toHaveLength(1);
    expect(groups['gemini']).toHaveLength(1);
  });

  it('returns empty object for empty input', () => {
    expect(groupByAgent([])).toEqual({});
  });

  it('preserves order within groups', () => {
    const profiles = [
      createProfile({ id: 'b', agent: 'claude', name: 'B Profile' }),
      createProfile({ id: 'a', agent: 'claude', name: 'A Profile' }),
    ];

    const groups = groupByAgent(profiles);
    expect(groups['claude']![0]!.id).toBe('b');
    expect(groups['claude']![1]!.id).toBe('a');
  });
});

// =============================================================================
// sortProfiles
// =============================================================================

describe('sortProfiles', () => {
  it('sorts authenticated profiles first', () => {
    const profiles = [
      createProfile({ id: '1', status: 'unauthenticated', agent: 'claude' }),
      createProfile({ id: '2', status: 'authenticated', agent: 'claude' }),
    ];

    const sorted = sortProfiles(profiles);
    expect(sorted[0]!.status).toBe('authenticated');
    expect(sorted[1]!.status).toBe('unauthenticated');
  });

  it('sorts by agent name within same status', () => {
    const profiles = [
      createProfile({ id: '1', status: 'authenticated', agent: 'grok' }),
      createProfile({ id: '2', status: 'authenticated', agent: 'claude' }),
      createProfile({ id: '3', status: 'authenticated', agent: 'chatgpt' }),
    ];

    const sorted = sortProfiles(profiles);
    expect(sorted[0]!.agent).toBe('chatgpt');
    expect(sorted[1]!.agent).toBe('claude');
    expect(sorted[2]!.agent).toBe('grok');
  });

  it('sorts expired before unauthenticated', () => {
    const profiles = [
      createProfile({ id: '1', status: 'unauthenticated' }),
      createProfile({ id: '2', status: 'expired' }),
    ];

    const sorted = sortProfiles(profiles);
    expect(sorted[0]!.status).toBe('expired');
    expect(sorted[1]!.status).toBe('unauthenticated');
  });

  it('does not mutate the original array', () => {
    const profiles = [
      createProfile({ id: '1', status: 'unauthenticated' }),
      createProfile({ id: '2', status: 'authenticated' }),
    ];

    const sorted = sortProfiles(profiles);
    expect(sorted).not.toBe(profiles);
    expect(profiles[0]!.status).toBe('unauthenticated');
  });

  it('returns empty array for empty input', () => {
    expect(sortProfiles([])).toEqual([]);
  });

  it('handles all four status types in correct order', () => {
    const profiles = [
      createProfile({ id: '1', status: 'unknown', agent: 'chatgpt' }),
      createProfile({ id: '2', status: 'unauthenticated', agent: 'chatgpt' }),
      createProfile({ id: '3', status: 'authenticated', agent: 'chatgpt' }),
      createProfile({ id: '4', status: 'expired', agent: 'chatgpt' }),
    ];

    const sorted = sortProfiles(profiles);
    expect(sorted.map(p => p.status)).toEqual([
      'authenticated',
      'expired',
      'unauthenticated',
      'unknown',
    ]);
  });
});

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Browser Profiles ViewModel
 *
 * Pure helper functions for browser profile management display logic in the WebUI.
 * These functions transform API-level BrowserProfile data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getAgentIcon, getProfileStatusColor, groupByAgent } from './browser-profiles-vm.js';
 *
 * const icon = getAgentIcon('claude');
 * const color = getProfileStatusColor('authenticated');
 * const grouped = groupByAgent(profiles);
 * ```
 */

import type {
  BrowserProfile,
  BrowserProfileAgent,
  BrowserProfileStatus,
} from '@agent-harbor/rest-client';

// =============================================================================
// Agent Display Helpers
// =============================================================================

/**
 * Returns an icon identifier for a browser agent type.
 *
 * @param agent - Browser agent type
 * @returns Icon name suitable for the design system
 */
export function getAgentIcon(agent: BrowserProfileAgent): string {
  switch (agent) {
    case 'chatgpt':
      return 'cpu';
    case 'claude':
      return 'bot';
    case 'gemini':
      return 'sparkles';
    case 'grok':
      return 'zap';
    case 'custom':
      return 'globe';
  }
}

/**
 * Returns a human-readable label for a browser agent type.
 *
 * @param agent - Browser agent type
 * @returns Display label (e.g., "ChatGPT", "Claude")
 */
export function getAgentLabel(agent: BrowserProfileAgent): string {
  switch (agent) {
    case 'chatgpt':
      return 'ChatGPT';
    case 'claude':
      return 'Claude';
    case 'gemini':
      return 'Gemini';
    case 'grok':
      return 'Grok';
    case 'custom':
      return 'Custom';
  }
}

// =============================================================================
// Status Display Helpers
// =============================================================================

/**
 * Returns a semantic color token for a profile status.
 *
 * @param status - Profile authentication status
 * @returns Semantic color token name
 */
export function getProfileStatusColor(status: BrowserProfileStatus): string {
  switch (status) {
    case 'authenticated':
      return 'green';
    case 'expired':
      return 'amber';
    case 'unauthenticated':
      return 'red';
    case 'unknown':
      return 'gray';
  }
}

/**
 * Returns a human-readable label for a profile status.
 *
 * @param status - Profile authentication status
 * @returns Display label (e.g., "Authenticated", "Expired")
 */
export function getProfileStatusLabel(status: BrowserProfileStatus): string {
  switch (status) {
    case 'authenticated':
      return 'Authenticated';
    case 'expired':
      return 'Expired';
    case 'unauthenticated':
      return 'Unauthenticated';
    case 'unknown':
      return 'Unknown';
  }
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a profile directory path for display by truncating
 * and showing just the profile name portion.
 *
 * @param directory - Full path to profile directory
 * @returns Truncated display path
 */
export function formatProfilePath(directory: string): string {
  if (!directory) return '';

  const parts = directory.replace(/\\/g, '/').split('/');
  const profileName = parts[parts.length - 1] || parts[parts.length - 2] || directory;

  if (directory.length <= 40) {
    return directory;
  }

  // Show .../<last-two-segments>
  const lastTwo = parts.slice(-2).join('/');
  if (lastTwo.length <= 37) {
    return `.../${lastTwo}`;
  }

  return `.../${profileName}`;
}

// =============================================================================
// Grouping & Sorting
// =============================================================================

/**
 * Groups profiles by their agent type.
 *
 * @param profiles - Array of browser profiles
 * @returns Record mapping agent types to their profiles
 */
export function groupByAgent(profiles: BrowserProfile[]): Record<string, BrowserProfile[]> {
  const groups: Record<string, BrowserProfile[]> = {};

  for (const profile of profiles) {
    const key = profile.agent;
    if (!groups[key]) {
      groups[key] = [];
    }
    groups[key]!.push(profile);
  }

  return groups;
}

/**
 * Sorts profiles with authenticated first, then by agent name alphabetically.
 *
 * @param profiles - Array of browser profiles
 * @returns New sorted array
 */
export function sortProfiles(profiles: BrowserProfile[]): BrowserProfile[] {
  const statusOrder: Record<string, number> = {
    authenticated: 0,
    expired: 1,
    unauthenticated: 2,
    unknown: 3,
  };

  return [...profiles].sort((a, b) => {
    const statusDiff = (statusOrder[a.status] ?? 4) - (statusOrder[b.status] ?? 4);
    if (statusDiff !== 0) return statusDiff;
    return a.agent.localeCompare(b.agent);
  });
}

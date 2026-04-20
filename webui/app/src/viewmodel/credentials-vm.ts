/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Credentials ViewModel
 *
 * Pure helper functions for credential management display logic in the WebUI.
 * These functions transform API-level Credential data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getCredentialStatusColor, groupByAgentType, formatCredentialAge } from './credentials-vm';
 *
 * const color = getCredentialStatusColor('active');
 * const grouped = groupByAgentType(credentials);
 * const age = formatCredentialAge('2026-01-15T10:00:00Z');
 * ```
 */

import type { Credential, CredentialStatus } from '@agent-harbor/rest-client';

// =============================================================================
// Type Display Helpers
// =============================================================================

/**
 * Returns a semantic color token for a credential status.
 *
 * @param status - Credential status
 * @returns Semantic color token name
 */
export function getCredentialStatusColor(status: CredentialStatus): string {
  switch (status) {
    case 'active':
      return 'green';
    case 'expired':
      return 'amber';
    case 'invalid':
      return 'red';
  }
}

/**
 * Returns a human-readable label for a credential status.
 *
 * @param status - Credential status
 * @returns Display label (e.g., "Active", "Expired")
 */
export function getCredentialStatusLabel(status: CredentialStatus): string {
  switch (status) {
    case 'active':
      return 'Active';
    case 'expired':
      return 'Expired';
    case 'invalid':
      return 'Invalid';
  }
}

/**
 * Returns an icon identifier for an agent type.
 *
 * Maps known agent types to specific icons; unknown types get a generic icon.
 *
 * @param agentType - Agent type string (e.g., "Claude Code", "GitHub Copilot")
 * @returns Icon name suitable for the design system
 */
export function getAgentTypeIcon(agentType: string): string {
  const normalized = agentType.toLowerCase();

  if (normalized.includes('claude')) return 'bot';
  if (normalized.includes('copilot') || normalized.includes('github')) return 'github';
  if (normalized.includes('codex') || normalized.includes('openai')) return 'cpu';
  if (normalized.includes('gemini') || normalized.includes('google')) return 'sparkles';

  return 'key';
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a credential creation date as a human-readable age.
 *
 * - Under 1 day: "Today"
 * - Under 7 days: "Xd ago"
 * - Under 30 days: "Xw ago"
 * - Under 365 days: "Xmo ago"
 * - Otherwise: "Xy ago"
 *
 * @param createdAt - ISO 8601 timestamp
 * @param now - Current time (injectable for testing)
 * @returns Formatted age string
 */
export function formatCredentialAge(createdAt: string, now?: Date): string {
  const created = new Date(createdAt);
  const current = now ?? new Date();
  const diffMs = current.getTime() - created.getTime();
  const diffDays = Math.floor(diffMs / 86400000);

  if (diffDays < 1) {
    return 'Today';
  }

  if (diffDays < 7) {
    return `${diffDays}d ago`;
  }

  const diffWeeks = Math.floor(diffDays / 7);
  if (diffDays < 30) {
    return `${diffWeeks}w ago`;
  }

  const diffMonths = Math.floor(diffDays / 30);
  if (diffDays < 365) {
    return `${diffMonths}mo ago`;
  }

  const diffYears = Math.floor(diffDays / 365);
  return `${diffYears}y ago`;
}

// =============================================================================
// Grouping
// =============================================================================

/**
 * Groups credentials by their agent type.
 *
 * @param credentials - Array of credentials
 * @returns Record mapping agent type strings to their credentials
 */
export function groupByAgentType(credentials: Credential[]): Record<string, Credential[]> {
  const groups: Record<string, Credential[]> = {};

  for (const credential of credentials) {
    if (!groups[credential.agentType]) {
      groups[credential.agentType] = [];
    }
    groups[credential.agentType].push(credential);
  }

  return groups;
}

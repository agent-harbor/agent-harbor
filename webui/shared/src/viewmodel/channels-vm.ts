/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Channels ViewModel
 *
 * Pure helper functions for notification channel display logic in the WebUI.
 * These functions transform API-level NotificationChannel data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getChannelIcon, getChannelStatusColor, validateChannelConfig } from './channels-vm.js';
 *
 * const icon = getChannelIcon('slack');
 * const color = getChannelStatusColor('connected');
 * const errors = validateChannelConfig('webhook', { url: '' });
 * ```
 */

import type { ChannelType, ChannelStatus } from '@agent-harbor/rest-client';

// =============================================================================
// Type Display Helpers
// =============================================================================

/**
 * Returns an icon identifier for a channel type.
 *
 * @param type - Channel type
 * @returns Icon name suitable for the design system
 */
export function getChannelIcon(type: ChannelType): string {
  switch (type) {
    case 'slack':
      return 'message-square';
    case 'email':
      return 'mail';
    case 'webhook':
      return 'webhook';
    case 'desktop':
      return 'monitor';
  }
}

/**
 * Returns a semantic color token for a channel status.
 *
 * @param status - Channel connection status
 * @returns Semantic color token name
 */
export function getChannelStatusColor(status: ChannelStatus): string {
  switch (status) {
    case 'connected':
      return 'green';
    case 'disconnected':
      return 'gray';
    case 'error':
      return 'red';
  }
}

/**
 * Returns a human-readable label for a channel status.
 *
 * @param status - Channel connection status
 * @returns Display label (e.g., "Connected", "Disconnected")
 */
export function getChannelStatusLabel(status: ChannelStatus): string {
  switch (status) {
    case 'connected':
      return 'Connected';
    case 'disconnected':
      return 'Disconnected';
    case 'error':
      return 'Error';
  }
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a "last used" date as a relative or absolute time string.
 *
 * - Under 1 hour: "Xm ago"
 * - Under 24 hours: "Xh ago"
 * - Under 7 days: "Xd ago"
 * - Otherwise: short date string
 * - Undefined: "Never"
 *
 * @param date - ISO 8601 timestamp or undefined
 * @param now - Current time (injectable for testing)
 * @returns Formatted time string
 */
export function formatLastUsed(date: string | undefined, now?: Date): string {
  if (!date) {
    return 'Never';
  }

  const used = new Date(date);
  const current = now ?? new Date();
  const diffMs = current.getTime() - used.getTime();
  const diffMinutes = Math.floor(diffMs / 60000);

  if (diffMinutes < 60) {
    return `${diffMinutes}m ago`;
  }

  const diffHours = Math.floor(diffMinutes / 60);
  if (diffHours < 24) {
    return `${diffHours}h ago`;
  }

  const diffDays = Math.floor(diffHours / 24);
  if (diffDays < 7) {
    return `${diffDays}d ago`;
  }

  return used.toLocaleDateString('en-US', { month: 'short', day: 'numeric' });
}

// =============================================================================
// Validation
// =============================================================================

/**
 * Validates channel configuration for a given channel type.
 *
 * Returns an array of error messages. An empty array means the config is valid.
 *
 * @param type - Channel type
 * @param config - Channel configuration to validate
 * @returns Array of validation error messages (empty if valid)
 */
export function validateChannelConfig(type: ChannelType, config: Record<string, string>): string[] {
  const errors: string[] = [];

  switch (type) {
    case 'slack':
      if (!config['webhookUrl']?.trim()) {
        errors.push('Webhook URL is required');
      }
      if (!config['channel']?.trim()) {
        errors.push('Channel name is required');
      }
      break;
    case 'email':
      if (!config['address']?.trim()) {
        errors.push('Email address is required');
      }
      break;
    case 'webhook':
      if (!config['url']?.trim()) {
        errors.push('URL is required');
      }
      break;
    case 'desktop':
      // Desktop notifications require no additional config
      break;
  }

  return errors;
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * View-layer helper for mapping session status enums to display properties.
 *
 * This file lives in the View layer (not ViewModel) because it contains:
 * - CSS class names (presentation)
 * - Icon characters (could be i18n/theme-specific)
 *
 * The ViewModel exposes only `sessionStatus: string` (the enum value).
 * The View uses this helper to map the enum to visual properties.
 */

import type { SessionStatus } from '~/lib/api';

/** Visual properties for a session status indicator. */
export interface StatusDisplayInfo {
  /** Unicode icon character for the status */
  icon: string;
  /** Tailwind CSS text color class for the icon */
  color: string;
  /** Tailwind CSS background color class for the status badge */
  bg: string;
}

/**
 * Maps a session status to its visual representation (icon, color, background).
 *
 * The mapping follows these conventions:
 * - Green dot: actively running
 * - Yellow dot: queued/waiting
 * - Blue dot: provisioning or resuming
 * - Orange pause: paused/pausing
 * - Red stop: stopping
 * - Gray check: completed/stopped
 * - Red cross: failed/cancelled
 *
 * @param status - The session status to map
 * @returns Visual properties for the status indicator
 */
export const getStatusDisplay = (status: SessionStatus | string): StatusDisplayInfo => {
  switch (status) {
    case 'running':
      return { icon: '●', color: 'text-green-600', bg: 'bg-green-50' };
    case 'queued':
      return { icon: '●', color: 'text-yellow-600', bg: 'bg-yellow-50' };
    case 'provisioning':
      return { icon: '●', color: 'text-blue-600', bg: 'bg-blue-50' };
    case 'pausing':
    case 'paused':
      return { icon: '⏸', color: 'text-orange-600', bg: 'bg-orange-50' };
    case 'resuming':
      return { icon: '●', color: 'text-blue-600', bg: 'bg-blue-50' };
    case 'stopping':
      return { icon: '⏹', color: 'text-red-600', bg: 'bg-red-50' };
    case 'stopped':
    case 'completed':
      return { icon: '✓', color: 'text-gray-600', bg: 'bg-gray-50' };
    case 'failed':
    case 'cancelled':
      return { icon: '✗', color: 'text-red-600', bg: 'bg-red-50' };
    default:
      return { icon: '?', color: 'text-gray-600', bg: 'bg-gray-50' };
  }
};

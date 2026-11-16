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

import type { SessionStatus } from '../../../api.js';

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
      return { icon: '●', color: 'text-status-success', bg: 'bg-status-success/10' };
    case 'queued':
      return { icon: '●', color: 'text-status-warning', bg: 'bg-status-warning/10' };
    case 'provisioning':
      return { icon: '●', color: 'text-brand-primary', bg: 'bg-brand-light' };
    // A budget pause (`paused_by_budget`) is a pause; its banner and approval
    // actions are the session view's (Spend-Circuit-Breakers M5).
    case 'pausing':
    case 'paused':
    case 'paused_by_budget':
      return { icon: '⏸', color: 'text-status-active', bg: 'bg-status-active/10' };
    case 'resuming':
      return { icon: '●', color: 'text-brand-primary', bg: 'bg-brand-light' };
    case 'stopping':
      return { icon: '⏹', color: 'text-status-error', bg: 'bg-status-error/10' };
    // `finished` (work ended, resources still held) and `reclaimed` (resources
    // released) render like `completed`: the work ended and nothing is claimed
    // to have gone wrong. Without arms of their own they would fall through to
    // the `?` default, which is what an unrecognized status gets.
    // `interrupted` (a lost execution, NI-OD5) renders like `stopped`, which
    // it was written as before.
    case 'stopped':
    case 'interrupted':
    case 'completed':
    case 'finished':
    case 'reclaimed':
      return { icon: '✓', color: 'text-muted', bg: 'bg-surface-hover' };
    case 'failed':
    case 'cancelled':
      return { icon: '✗', color: 'text-status-error', bg: 'bg-status-error/10' };
    default:
      return { icon: '?', color: 'text-muted', bg: 'bg-surface-hover' };
  }
};

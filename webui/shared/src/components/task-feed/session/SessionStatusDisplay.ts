/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * View-layer helper for mapping session status enums to a glyph and a colour.
 *
 * This file lives in the View layer (not ViewModel) because it contains:
 * - CSS class names (presentation)
 * - Icon characters (could be i18n/theme-specific)
 *
 * The ViewModel exposes only `sessionStatus: string` (the enum value).
 * The View uses this helper to map the enum to visual properties.
 */

import type { SessionStatus } from '../../../api.js';
import { STATUS_ICON_CLASS, statusTone } from '../../common/status-tone.js';

/** Visual properties for a session status indicator. */
export interface StatusDisplayInfo {
  /** Unicode icon character for the status */
  icon: string;
  /** Text color class for the icon (the status tone's, common/status-tone) */
  color: string;
}

/**
 * Maps a session status to its glyph and its colour. The colour is the shared
 * status tone (common/status-tone): blue running, violet queued or starting,
 * slate paused or stopping, green completed, grey stopped or cancelled, red
 * failed; the glyph says the same without the colour.
 *
 * @param status - The session status to map
 * @returns Visual properties for the status indicator
 */
export const getStatusDisplay = (status: SessionStatus | string): StatusDisplayInfo => {
  const color = STATUS_ICON_CLASS[statusTone(status)];
  switch (status) {
    case 'running':
    case 'queued':
    case 'provisioning':
    case 'resuming':
      return { icon: '●', color };
    // A budget pause (`paused_by_budget`) is a pause; its banner and approval
    // actions are the session view's (Spend-Circuit-Breakers M5).
    case 'pausing':
    case 'paused':
    case 'paused_by_budget':
      return { icon: '⏸', color };
    case 'stopping':
      return { icon: '⏹', color };
    // `finished` (work ended, resources still held) and `reclaimed` (resources
    // released) render like `completed`: the work ended and nothing is claimed
    // to have gone wrong. `interrupted` (a lost execution, NI-OD5) renders like
    // `stopped`, which it was written as before.
    case 'stopped':
    case 'interrupted':
    case 'completed':
    case 'finished':
    case 'reclaimed':
      return { icon: '✓', color };
    case 'failed':
    case 'cancelled':
      return { icon: '✗', color };
    default:
      return { icon: '?', color };
  }
};

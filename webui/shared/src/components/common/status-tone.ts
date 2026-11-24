/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one mapping from a status (a session's, a task's, a campaign's, a
 * check's) to its colour, for every chip, dot, ring and status word of the
 * WebUI. The colours are app.css's semantic status tokens (`--status-<tone>`
 * for a dot or ring, `--status-<tone>-text` for the word, the tint for a
 * chip), legible in both themes; no palette class carries a status.
 *
 * - active: running, resuming, working — work in progress (blue).
 * - queued: queued, provisioning, starting — about to run (violet).
 * - waiting: waiting for input, review or approval (amber).
 * - warning: stuck, stalled (orange).
 * - error: failed, failing (red).
 * - success: completed, finished, passing, merged (green).
 * - paused: paused, pausing, stopping (slate).
 * - skipped: cancelled, stopped, interrupted, skipped (grey).
 * - neutral: idle, planned, pending and anything unknown (grey).
 *
 * A pure view helper: class names only.
 */

/** The colour family of a status. */
export type StatusTone =
  | 'active'
  | 'queued'
  | 'waiting'
  | 'warning'
  | 'error'
  | 'success'
  | 'paused'
  | 'skipped'
  | 'neutral';

/** The tone of a status string, whatever entity it belongs to. */
export function statusTone(status: string | null | undefined): StatusTone {
  switch (status?.toLowerCase()) {
    case 'running':
    case 'resuming':
    case 'working':
    case 'active':
    case 'in_progress':
    case 'in-progress':
      return 'active';
    case 'queued':
    case 'provisioning':
    case 'starting':
      return 'queued';
    case 'waiting':
    case 'waiting for review':
    case 'awaiting_input':
    case 'needs_input':
      return 'waiting';
    case 'stalled':
    case 'stuck':
      return 'warning';
    case 'failed':
    case 'failing':
    case 'error':
      return 'error';
    case 'completed':
    case 'finished':
    case 'reclaimed':
    case 'passing':
    case 'merged':
    case 'landing':
      return 'success';
    case 'paused':
    case 'pausing':
    case 'paused_by_budget':
    case 'stopping':
      return 'paused';
    case 'cancelled':
    case 'stopped':
    case 'interrupted':
    case 'skipped':
      return 'skipped';
    default:
      return 'neutral';
  }
}

/** The status as a word (`Running`): the tone's text token, AA on every surface. */
export const STATUS_TEXT_CLASS: Record<StatusTone, string> = {
  active: 'text-status-active-text',
  queued: 'text-status-queued-text',
  waiting: 'text-status-waiting-text',
  warning: 'text-status-warning-text',
  error: 'text-status-error-text',
  success: 'text-status-success-text',
  paused: 'text-status-paused-text',
  skipped: 'text-status-skipped-text',
  neutral: 'text-status-neutral-text',
};

/** A filled dot or rail (`bg-…`), >= 3:1 on every surface. */
export const STATUS_DOT_CLASS: Record<StatusTone, string> = {
  active: 'bg-status-active',
  queued: 'bg-status-queued',
  waiting: 'bg-status-waiting',
  warning: 'bg-status-warning',
  error: 'bg-status-error',
  success: 'bg-status-success',
  paused: 'bg-status-paused',
  skipped: 'bg-status-skipped',
  neutral: 'bg-status-neutral',
};

/** A glyph or ring drawn in `currentColor` (an icon, an SVG stroke), >= 3:1. */
export const STATUS_ICON_CLASS: Record<StatusTone, string> = {
  active: 'text-status-active',
  queued: 'text-status-queued',
  waiting: 'text-status-waiting',
  warning: 'text-status-warning',
  error: 'text-status-error',
  success: 'text-status-success',
  paused: 'text-status-paused',
  skipped: 'text-status-skipped',
  neutral: 'text-status-neutral',
};

/**
 * A status chip (the session and task cards' status, an API key's state): the
 * one `.chip` (app.css) in the state's tone, so every status word is the same
 * 11 px uppercase tinted chip wherever it sits.
 */
export const STATUS_PILL_CLASS: Record<StatusTone, string> = {
  active: 'chip chip-active',
  queued: 'chip chip-queued',
  waiting: 'chip chip-waiting',
  warning: 'chip chip-warning',
  error: 'chip chip-error',
  success: 'chip chip-success',
  paused: 'chip chip-paused',
  skipped: 'chip chip-skipped',
  neutral: 'chip chip-neutral',
};

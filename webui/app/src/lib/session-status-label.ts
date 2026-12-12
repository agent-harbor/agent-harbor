/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A session status as the interface names it (specs/Localization.md § Message
 * API). The REST contract's status values stay English in data and requests;
 * this table is what a person reads. A status the table does not know (a
 * newer server) is shown as the server sent it.
 */

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

/** The session statuses this client names. */
export type KnownSessionStatus =
  | 'running'
  | 'queued'
  | 'provisioning'
  | 'paused'
  | 'pausing'
  | 'resuming'
  | 'stopping'
  | 'stopped'
  | 'interrupted'
  | 'completed'
  | 'failed'
  | 'cancelled';

/** Each known session status's label. */
export const SESSION_STATUS_LABEL: Readonly<Record<KnownSessionStatus, Msg>> = {
  running: t({ ctx: 'session status' })`Running`,
  queued: t({ ctx: 'session status' })`Queued`,
  provisioning: t({ ctx: 'session status' })`Provisioning`,
  paused: t({ ctx: 'session status' })`Paused`,
  pausing: t({ ctx: 'session status' })`Pausing`,
  resuming: t({ ctx: 'session status' })`Resuming`,
  stopping: t({ ctx: 'session status' })`Stopping`,
  stopped: t({ ctx: 'session status' })`Stopped`,
  interrupted: t({ ctx: 'session status' })`Interrupted`,
  completed: t({ ctx: 'session status' })`Completed`,
  failed: t({ ctx: 'session status' })`Failed`,
  cancelled: t({ ctx: 'session status' })`Cancelled`,
};

/** `status` in the current locale, or as sent when the table does not know it. */
export function sessionStatusLabel(status: string): string {
  return Object.hasOwn(SESSION_STATUS_LABEL, status)
    ? format(SESSION_STATUS_LABEL[status as KnownSessionStatus])
    : status;
}

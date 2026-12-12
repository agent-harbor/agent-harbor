/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A session status as the interface names it (specs/Localization.md § Message
 * API). The REST contract's status values stay English in data and requests;
 * this table is what a person reads. A status the table does not know (a
 * newer server) is shown as the server sent it.
 */

import type { SessionStatus } from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

/** Each known session status's label. */
export const SESSION_STATUS_LABEL: Readonly<Record<SessionStatus, Msg>> = {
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
  finished: t({ ctx: 'session status' })`Finished`,
  reclaimed: t({ ctx: 'session status' })`Reclaimed`,
  paused_by_budget: t({ ctx: 'session status' })`Paused by budget`,
};

/** `status` in the current locale, or as sent when the table does not know it. */
export function sessionStatusLabel(status: string): string {
  return Object.hasOwn(SESSION_STATUS_LABEL, status)
    ? format(SESSION_STATUS_LABEL[status as SessionStatus])
    : status;
}

/**
 * A campaign's or initiative's state as the sidebar names it: a plan's states
 * (ux-ledger v1.1 § 3) and `waiting`, which the sidebar shows while something
 * under it waits on the operator. Another state is shown as sent.
 */
const PLAN_STATE_LABEL: Readonly<Record<string, Msg>> = {
  planned: t({ ctx: 'plan state' })`Planned`,
  running: t({ ctx: 'plan state' })`Running`,
  completed: t({ ctx: 'plan state' })`Completed`,
  waiting: t({ ctx: 'plan state' })`Waiting`,
};

/** `state` in the current locale, or as sent when the table does not know it. */
export function planStateLabel(state: string): string {
  const label = Object.hasOwn(PLAN_STATE_LABEL, state) ? PLAN_STATE_LABEL[state] : undefined;
  return label ? format(label) : state;
}

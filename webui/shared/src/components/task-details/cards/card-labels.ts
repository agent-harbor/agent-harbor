/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Labels several cards of the activity feed and the task feed share, each one
 * message (specs/Localization.md § Message API: a message used from more than
 * one call site is written once), formatted at call time so they follow the
 * current locale.
 */

import { format, t } from '../../../l10n';

/** The decision actions of an approval card (sudo, domain, approval request, suggestion). */
export type ApprovalActionKind = 'approve' | 'approve-session' | 'deny';

/** An approval card's action button label. */
export function approvalActionLabel(action: ApprovalActionKind): string {
  switch (action) {
    case 'approve':
      return format(t({ ctx: 'verb' })`Approve`);
    case 'approve-session':
      return format(t`Approve for session`);
    case 'deny':
      return format(t({ ctx: 'verb' })`Deny`);
  }
}

/** "Cancel": the button that abandons an edit, a composer or a request. */
export const cancelLabel = (): string => format(t({ ctx: 'verb' })`Cancel`);

/** "Approving…": an approve button while its decision is being sent. */
export const approvingLabel = (): string => format(t`Approving…`);

/** "Reject": the button that refuses a request or a confirmation. */
export const rejectLabel = (): string => format(t({ ctx: 'verb' })`Reject`);

/** "Stop": the button that stops a running command, session or task. */
export const stopLabel = (): string => format(t({ ctx: 'verb' })`Stop`);

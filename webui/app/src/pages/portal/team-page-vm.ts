/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The members page's ViewModel (`/portal/team`, M5; WTA-AREQ4): an
 * organization page that is the platform's, plus the acting member (their
 * id and role) and the plan's seat limit (null: unlimited), which gate the
 * page's role changes and invitations.
 */

import type { Accessor } from 'solid-js';
import type { TeamApi } from '@agent-harbor/platform-contract/team';

import { createOrgPlatformPageVM, type OrgPlatformPageVM } from './org-platform-page-vm';

export interface TeamPageVM extends OrgPlatformPageVM<TeamApi> {
  currentUserId: Accessor<string>;
  currentUserRole: Accessor<string>;
  seatLimit: Accessor<number | null>;
}

export function createTeamPageVM(
  api: TeamApi,
  options: {
    orgId: Accessor<string>;
    currentUserId: Accessor<string>;
    currentUserRole: Accessor<string>;
    seatLimit: Accessor<number | null>;
  },
): TeamPageVM {
  return {
    ...createOrgPlatformPageVM(api, { orgId: options.orgId }),
    currentUserId: options.currentUserId,
    currentUserRole: options.currentUserRole,
    seatLimit: options.seatLimit,
  };
}

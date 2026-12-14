/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Team Management Page (thin route shell, M5).
 *
 * Gates on the `teams` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `TeamPage` from the platform
 * submodule via the `@agent-harbor/platform-contract/team` seam
 * (pages/portal/TeamPageView). The shell supplies the member calls
 * (`usePortalPlatformServices`) and the org context (org id + the acting
 * user's id/role + the plan's seat limit) resolved from the platform context; all team logic (member list load,
 * role-change + remove confirmations, invite modal, seat-limit gating) lives in
 * the commercial component + its viewmodel.
 *
 * The org context comes from `/api/v1/user/me` (PlatformContext), which the
 * backend authors from `org_members` per request. Until a user has joined an org
 * the page shows a short "no organization" notice rather than calling the API
 * with an empty org id.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { TeamPageView } from '~/pages/portal/TeamPageView';
import { createTeamPageVM } from '~/pages/portal/team-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function TeamRoute() {
  const { user } = usePlatform();
  const vm = createTeamPageVM(usePortalPlatformServices().team, {
    orgId: () => user()?.orgId ?? '',
    currentUserId: () => user()?.id ?? '',
    currentUserRole: () => user()?.orgRole ?? 'viewer',
    // The plan's seat entitlement rides on the user payload; absent: unlimited.
    seatLimit: () => {
      const limit = user()?.orgSeatLimit;
      return typeof limit === 'number' ? limit : null;
    },
  });
  return (
    <>
      <Title>{format(t`Team Management - Agent Harbor`)}</Title>
      <TeamPageView vm={vm} />
    </>
  );
}

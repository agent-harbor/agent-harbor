/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * First-class TEAM MANAGEMENT page route (thin shell, Org-Team OT7).
 *
 * Gates on the `teams` platform capability: in local / OSS mode the
 * `PlatformOnly` guard renders the UpgradeCTA stub, and in a platform deployment
 * it renders the real `TeamManagementPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/team` seam
 * (pages/portal/TeamManagementPageView). The shell supplies the team calls
 * (`usePortalPlatformServices`) and the org id resolved from the platform
 * context; all team logic (create /
 * rename / delete teams, member roster + team-role assignment) lives in the
 * commercial component + its `team-management-vm` viewmodel.
 *
 * This is the twin of the CFG5 `org-config` route-shell for the first-class
 * `teams` entity — NOT the M5 `team` route (which manages the `org_members`
 * roster). The org context comes from `/api/v1/user/me` (PlatformContext); until
 * a user has joined an org the page shows a short "no organization" notice rather
 * than calling the API with an empty org id.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { TeamManagementPageView } from '~/pages/portal/TeamManagementPageView';
import { createOrgPlatformPageVM } from '~/pages/portal/org-platform-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function TeamManagementRoute() {
  const { user } = usePlatform();
  const vm = createOrgPlatformPageVM(usePortalPlatformServices().teamManagement, {
    orgId: () => user()?.orgId ?? '',
  });
  return (
    <>
      <Title>{format(t`Teams - Agent Harbor`)}</Title>
      <TeamManagementPageView vm={vm} />
    </>
  );
}

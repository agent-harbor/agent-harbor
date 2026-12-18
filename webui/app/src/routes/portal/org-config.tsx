/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org/People/Grants configuration editor route (thin shell, Configuration-System
 * Reform CFG5).
 *
 * Gates on the `orgAccess` platform capability: in local / OSS mode the
 * `PlatformOnly` guard renders the UpgradeCTA stub, and in a platform deployment
 * it renders the real `OrgConfigEditorPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/settings` seam
 * (pages/portal/OrgConfigPageView). The shell supplies the configuration calls
 * (`usePortalPlatformServices`) and the org id resolved from the platform
 * context; all editor logic
 * (load, roles/people/grants edit, optimistic-concurrency save) lives in the
 * commercial component + its viewmodel.
 *
 * Mirrors the M13 settings route-shell idiom exactly. The org context comes from
 * `/api/v1/user/me` (PlatformContext); until a user has joined an org the page
 * shows a short "no organization" notice rather than calling the API with an
 * empty org id.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { OrgConfigPageView } from '~/pages/portal/OrgConfigPageView';
import { createOrgPlatformPageVM } from '~/pages/portal/org-platform-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function OrgConfigRoute() {
  const { user } = usePlatform();
  const vm = createOrgPlatformPageVM(usePortalPlatformServices().orgConfig, {
    orgId: () => user()?.orgId ?? '',
  });
  return (
    <>
      <Title>{format(t`Organization & People - Agent Harbor`)}</Title>
      <OrgConfigPageView vm={vm} />
    </>
  );
}

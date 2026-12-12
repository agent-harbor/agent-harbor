/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Organization Settings Page (thin route shell, M13).
 *
 * Gates on the `teams` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `OrgSettingsPage` from the
 * platform submodule via the `@agent-harbor/platform-contract/settings` seam.
 * (pages/portal/OrgSettingsPageView). The shell supplies the settings calls
 * (`usePortalPlatformServices`) and the org id resolved from the platform
 * context; all settings logic (load, name/logo/defaults edit, the type-to-
 * confirm deletion SAGA + its cutover/retained/failure/completion status) lives
 * in the commercial component + its viewmodel.
 *
 * This mirrors the M5 team / M11 executors route-shell idiom exactly. The org
 * context comes from `/api/v1/user/me` (PlatformContext); until a user has
 * joined an org the page shows a short "no organization" notice rather than
 * calling the API with an empty org id.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { OrgSettingsPageView } from '~/pages/portal/OrgSettingsPageView';
import { createOrgPlatformPageVM } from '~/pages/portal/org-platform-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function SettingsRoute() {
  const { user } = usePlatform();
  const vm = createOrgPlatformPageVM(usePortalPlatformServices().orgSettings, {
    orgId: () => user()?.orgId ?? '',
  });
  return (
    <>
      <Title>{format(t`Organization Settings - Agent Harbor`)}</Title>
      <OrgSettingsPageView vm={vm} />
    </>
  );
}

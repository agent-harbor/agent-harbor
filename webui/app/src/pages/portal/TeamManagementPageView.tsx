/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The teams page (`/portal/team-management`, Org-Team OT7): the
 * organization's teams, their members and roles (the first-class `teams`
 * entity, not the organization's member roster on `/portal/team`). It needs
 * the platform's `teams` capability (elsewhere, the upgrade card) and an
 * organization; the page is the platform's, through the
 * `@agent-harbor/platform-contract/team` seam (without the platform
 * submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { TeamManagementPage, type TeamManagementApi } from '@agent-harbor/platform-contract/team';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import { NoOrganization } from './NoOrganization';
import type { OrgPlatformPageVM } from './org-platform-page-vm';

export function TeamManagementPageView(props: {
  vm: OrgPlatformPageVM<TeamManagementApi>;
}): JSX.Element {
  return (
    <PlatformOnly feature="teams" featureLabel={format(t`Teams`)}>
      <Show when={props.vm.orgId()} fallback={<NoOrganization title={t`Your teams`} />}>
        {orgId => <TeamManagementPage api={props.vm.api} orgId={orgId()} />}
      </Show>
    </PlatformOnly>
  );
}

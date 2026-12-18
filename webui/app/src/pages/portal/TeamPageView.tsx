/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The organization members page (`/portal/team`, M5): the members, their
 * roles, invitations and the seat limit. It needs the platform's `teams`
 * capability (elsewhere, the upgrade card) and an organization; the page is
 * the platform's, through the `@agent-harbor/platform-contract/team` seam
 * (without the platform submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { TeamPage } from '@agent-harbor/platform-contract/team';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import { NoOrganization } from './NoOrganization';
import type { TeamPageVM } from './team-page-vm';

export function TeamPageView(props: { vm: TeamPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="teams" featureLabel={format(t`Team Management`)}>
      <Show when={props.vm.orgId()} fallback={<NoOrganization title={t`Organization members`} />}>
        {orgId => (
          <TeamPage
            api={props.vm.api}
            orgId={orgId()}
            currentUserId={props.vm.currentUserId()}
            currentUserRole={props.vm.currentUserRole()}
            seatLimit={props.vm.seatLimit()}
          />
        )}
      </Show>
    </PlatformOnly>
  );
}

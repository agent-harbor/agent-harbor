/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The organization & people page (`/portal/org-config`, Configuration-System
 * Reform CFG5): the organization's roles, people and grants, saved with
 * optimistic concurrency. It needs the platform's `orgAccess` capability
 * (elsewhere, the upgrade card) and an organization; the editor is the
 * platform's, through the `@agent-harbor/platform-contract/settings` seam
 * (without the platform submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { OrgConfigEditorPage, type OrgConfigApi } from '@agent-harbor/platform-contract/settings';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import { NoOrganization } from './NoOrganization';
import type { OrgPlatformPageVM } from './org-platform-page-vm';

export function OrgConfigPageView(props: { vm: OrgPlatformPageVM<OrgConfigApi> }): JSX.Element {
  return (
    <PlatformOnly feature="orgAccess" featureLabel={format(t`Organization & People`)}>
      <Show when={props.vm.orgId()} fallback={<NoOrganization title={t`Organization & People`} />}>
        {orgId => <OrgConfigEditorPage api={props.vm.api} orgId={orgId()} />}
      </Show>
    </PlatformOnly>
  );
}

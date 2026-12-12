/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The organization settings page (`/portal/settings`, M13): the
 * organization's name, logo and defaults, and its deletion. It needs the
 * platform's `teams` capability (elsewhere, the upgrade card) and an
 * organization; the page is the platform's, through the
 * `@agent-harbor/platform-contract/settings` seam (without the platform
 * submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { OrgSettingsPage, type OrgSettingsApi } from '@agent-harbor/platform-contract/settings';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import { NoOrganization } from './NoOrganization';
import type { OrgPlatformPageVM } from './org-platform-page-vm';

export function OrgSettingsPageView(props: { vm: OrgPlatformPageVM<OrgSettingsApi> }): JSX.Element {
  return (
    <PlatformOnly feature="teams" featureLabel={format(t`Organization Settings`)}>
      <Show when={props.vm.orgId()} fallback={<NoOrganization title={t`Organization Settings`} />}>
        {orgId => <OrgSettingsPage api={props.vm.api} orgId={orgId()} />}
      </Show>
    </PlatformOnly>
  );
}

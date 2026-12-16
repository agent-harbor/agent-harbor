/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The executors page (`/portal/executors`, M11): the organization's managed
 * and bring-your-own executors. A deployment that offers neither shows the
 * upgrade card; a viewer in no organization, `NoOrganization`. The page is
 * the platform's, through the `@agent-harbor/platform-contract/executors`
 * seam (without the platform submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { ExecutorsPage } from '@agent-harbor/platform-contract/executors';

import { UpgradeCTA } from '../../components/platform/UpgradeCTA';
import type { ExecutorsPageVM } from './executors-page-vm';
import { NoOrganization } from './NoOrganization';

export function ExecutorsPageView(props: { vm: ExecutorsPageVM }): JSX.Element {
  return (
    <Show when={props.vm.offered()} fallback={<UpgradeCTA featureLabel={format(t`Executors`)} />}>
      <Show when={props.vm.orgId()} fallback={<NoOrganization title={t`Managed Executors`} />}>
        {orgId => (
          <ExecutorsPage
            api={props.vm.api}
            orgId={orgId()}
            managedExecutorsEnabled={props.vm.managedExecutors()}
            byoExecutorsEnabled={props.vm.byoExecutors()}
          />
        )}
      </Show>
    </Show>
  );
}

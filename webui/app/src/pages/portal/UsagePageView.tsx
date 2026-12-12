/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The usage page (`/portal/usage`, M9), on a hosted deployment
 * (`HostedOnlyRoute`). With the platform's `billing` capability it is the
 * platform's billing-aware usage page (seat and executor charts, breakdowns,
 * CSV export) through the `@agent-harbor/platform-contract/usage` seam, for
 * the viewer's organization; without it, the core usage view (quota bars and
 * stat cards over the portal API).
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { EnhancedUsagePage } from '@agent-harbor/platform-contract/usage';

import { HostedOnlyRoute } from '../../components/platform/HostedOnlyRoute';
import { PortalUsageChart } from '../../components/portal';
import { NoOrganization } from './NoOrganization';
import type { UsagePageVM } from './usage-page-vm';

function CoreUsageView(): JSX.Element {
  return (
    <div class="space-y-6" data-testid="core-usage-view">
      <div>
        <h2 class="text-xl font-semibold text-heading">{format(t`Usage Statistics`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(t`Monitor your resource usage and quota consumption.`)}
        </p>
      </div>
      <PortalUsageChart />
    </div>
  );
}

export function UsagePageView(props: { vm: UsagePageVM }): JSX.Element {
  return (
    <HostedOnlyRoute areaLabel={format(t`Usage statistics`)}>
      <Show when={props.vm.billing()} fallback={<CoreUsageView />}>
        <Show
          when={props.vm.orgId()}
          fallback={<NoOrganization title={t`Usage Statistics`} testId="usage-no-org" />}
        >
          {orgId => <EnhancedUsagePage api={props.vm.api} orgId={orgId()} />}
        </Show>
      </Show>
    </HostedOnlyRoute>
  );
}

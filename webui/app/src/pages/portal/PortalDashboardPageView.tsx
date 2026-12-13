/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A tenant portal page: the tenant's usage, quotas and API keys at a glance, on a hosted deployment
 * (`HostedOnlyRoute`; elsewhere it says the area is not available). The
 * component reads the portal API (`usePortalApi`: live, or a provider's
 * stand-in).
 */

import type { JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PortalDashboard } from '../../components/portal';
import { HostedOnlyRoute } from '../../components/platform/HostedOnlyRoute';

export function PortalDashboardPageView(): JSX.Element {
  return (
    <HostedOnlyRoute areaLabel={format(t`The tenant portal dashboard`)}>
      <PortalDashboard />
    </HostedOnlyRoute>
  );
}

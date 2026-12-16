/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Dashboard Page
 *
 * The main portal dashboard showing key metrics for the current tenant.
 * This is the landing page for /portal.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PortalDashboardPageView } from '../../pages/portal/PortalDashboardPageView';

export default function PortalDashboardPage() {
  return (
    <>
      <Title>{format(t`Dashboard - Agent Harbor Portal`)}</Title>
      <PortalDashboardPageView />
    </>
  );
}

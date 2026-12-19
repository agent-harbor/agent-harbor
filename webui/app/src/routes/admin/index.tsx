/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/admin`: the admin dashboard (key metrics, recent tenants, quick actions),
 * `AdminDashboardPageView` over `createAdminDashboardPageVM`; this route
 * supplies the admin API (live unless a provider supplies another).
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { AdminDashboardPageView } from '../../pages/admin/AdminDashboardPageView';
import { createAdminDashboardPageVM } from '../../pages/admin/admin-dashboard-page-vm';
import { useAdminApi } from '../../services/admin/context';

export default function AdminDashboard() {
  const vm = createAdminDashboardPageVM(useAdminApi());
  return (
    <>
      <Title>{format(t`Dashboard - Agent Harbor Admin`)}</Title>
      <AdminDashboardPageView vm={vm} />
    </>
  );
}

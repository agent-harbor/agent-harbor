/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

export function DashboardLoading() {
  return (
    <section
      data-testid="dashboard-loading"
      role="status"
      aria-live="polite"
      class="flex h-full min-h-64 items-center justify-center px-4 text-sm text-secondary"
    >
      <span class="me-3 size-4 animate-spin rounded-full border-2 border-bdr-interactive border-t-primary" />
      {format(t`Loading sessions...`)}
    </section>
  );
}

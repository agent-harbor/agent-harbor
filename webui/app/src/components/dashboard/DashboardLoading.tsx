/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export function DashboardLoading() {
  return (
    <section
      data-testid="dashboard-loading"
      role="status"
      aria-live="polite"
      class="flex h-full min-h-64 items-center justify-center px-4 text-sm text-zinc-400"
    >
      <span class="mr-3 size-4 animate-spin rounded-full border-2 border-zinc-700 border-t-zinc-200" />
      Loading sessions...
    </section>
  );
}

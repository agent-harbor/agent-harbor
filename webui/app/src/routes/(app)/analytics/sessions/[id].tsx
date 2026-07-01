/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Analytics — session view (deep-link destination stub).
 *
 * This route is the destination of the Task Details header "N halts prevented"
 * chip's deep-link (Session-Analytics M4). The chip produces an
 * `analytics-session` navigation intent routed here, mirroring the TUI
 * `SessionViewerNavIntent::OpenAnalyticsForSession` seam.
 *
 * The full Session Analytics screen (per-session / per-project / global metric
 * views: prevented halts, agent wait time, …) lands in **SA M5**. Until then
 * this is a documented placeholder so the M4 navigation seam resolves to a real
 * route instead of a 404.
 */

import { useParams } from '@solidjs/router';

export default function AnalyticsSessionPage() {
  const params = useParams();

  return (
    <div class="flex h-full flex-col items-center justify-center gap-3 bg-surface-page p-8 text-center">
      <div
        class="rounded-xl border border-bdr-subtle bg-surface-card px-6 py-8"
        data-testid="analytics-session-view"
        data-session-id={params['id']}
      >
        <h1 class="mb-2 text-base font-semibold text-heading">Session Analytics</h1>
        <p class="text-sm text-muted" data-testid="analytics-session-id">
          Session <span class="font-mono text-secondary">{params['id']}</span>
        </p>
        <p class="mt-3 max-w-md text-xs text-muted">
          The full Session Analytics screen — prevented-halts breakdown, disk footprint, and agent
          wait-time metrics — lands in Session-Analytics M5. This view is the deep-link destination
          seam wired in M4.
        </p>
      </div>
    </div>
  );
}

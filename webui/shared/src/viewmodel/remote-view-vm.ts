/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Remote-View (headless desktop / noVNC) ViewModel
 *
 * Pure presentation ViewModel for the WebUI Remote View panel. Derives display
 * state from a {@link RemoteViewStatusResponse} returned by
 * `GET /api/v1/desktop/remote-view`: whether the view is embeddable, a
 * human-readable status label, and a semantic status color.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework
 * dependencies. All functions are pure and synchronous.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these semantic colors to Tailwind classes.
 *
 * **Usage**:
 * ```typescript
 * isRemoteViewActive(status);     // true when active && webClientUrl present
 * getRemoteViewStatusLabel(status); // 'Connected' | 'Starting…' | 'Inactive'
 * getRemoteViewStatusColor(status); // 'success' | 'warning' | 'muted'
 * ```
 */

import type { RemoteViewStatusResponse } from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * Semantic status color for the remote-view indicator. The View layer maps
 * these to concrete Tailwind classes (e.g. `success` → emerald).
 */
export type RemoteViewStatusColor = 'success' | 'warning' | 'muted';

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns `true` when the remote view is active AND a non-empty noVNC web
 * client URL is available — i.e. when the View can embed the live session in
 * an `<iframe>`. An active session without a reachable viewer URL is treated
 * as not-yet-embeddable.
 *
 * @param status - Remote-view status response (undefined while loading)
 * @returns Whether an embeddable remote view is available
 */
export function isRemoteViewActive(status?: RemoteViewStatusResponse): boolean {
  return Boolean(status?.active && status.webClientUrl && status.webClientUrl.length > 0);
}

/**
 * Returns a human-readable status label for the remote-view indicator.
 *
 * - Embeddable (active + URL) → "Connected"
 * - Active but no viewer URL yet (still spinning up) → "Starting…"
 * - Inactive / unknown → "Inactive"
 *
 * @param status - Remote-view status response (undefined while loading)
 * @returns Display label
 */
export function getRemoteViewStatusLabel(status?: RemoteViewStatusResponse): string {
  if (isRemoteViewActive(status)) {
    return format(t({ ctx: 'remote view status' })`Connected`);
  }
  if (status?.active) {
    return format(t({ ctx: 'remote view status' })`Starting…`);
  }
  return format(t({ ctx: 'remote view status' })`Inactive`);
}

/**
 * Returns a semantic color name for the remote-view status indicator.
 *
 * @param status - Remote-view status response (undefined while loading)
 * @returns Semantic color name (`success` | `warning` | `muted`)
 */
export function getRemoteViewStatusColor(status?: RemoteViewStatusResponse): RemoteViewStatusColor {
  if (isRemoteViewActive(status)) {
    return 'success';
  }
  if (status?.active) {
    return 'warning';
  }
  return 'muted';
}

/**
 * Formats the connected-viewer count as a short, pluralized summary suitable
 * for a status line (e.g. "1 viewer", "3 viewers"). Returns "No viewers" for a
 * zero or missing count.
 *
 * @param status - Remote-view status response (undefined while loading)
 * @returns Pluralized viewer-count summary
 */
export function getRemoteViewViewerSummary(status?: RemoteViewStatusResponse): string {
  const count = status?.viewerCount ?? 0;
  if (count <= 0) {
    return format(t`No viewers`);
  }
  return format(
    tn(
      '{$count} viewer',
      '{$count} viewers',
      { count },
      {
        comment: 'count: people watching the remote desktop view',
      },
    ),
  );
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Team Management component.
 *
 * Team management (members table, role changes, invitations, seat limits) is a
 * platform (commercial) feature. The open-dashboard route shell renders the real
 * page ONLY when the platform `teams` capability is enabled (`PlatformOnly`); in
 * local/OSS mode the shell shows the UpgradeCTA instead and this component is
 * never mounted. It exists purely to keep the
 * `@agent-harbor/platform-contract/team` import seam resolvable when the private
 * `platform/` submodule is absent (so the dashboard builds in the ABSENT matrix
 * configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/team/`.
 */

import type { JSX } from 'solid-js';
import type { TeamApi } from '../viewmodel/team-vm';
import type { TeamManagementApi } from '../viewmodel/team-management-vm';

export type { TeamApi };
export type { TeamManagementApi };

/** Mirrors the commercial `TeamPageProps` so the seam is type-compatible. */
export interface TeamPageProps {
  api: TeamApi;
  orgId: string;
  currentUserId: string;
  currentUserRole: string;
  seatLimit: number | null;
}

export function TeamPage(_props: TeamPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Team management is available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Org-Team OT7: the first-class TEAM MANAGEMENT page OSS fallback.
// ---------------------------------------------------------------------------

/** Mirrors the commercial `TeamManagementPageProps` for seam compatibility. */
export interface TeamManagementPageProps {
  api: TeamManagementApi;
  orgId: string;
}

/**
 * OSS fallback for the commercial first-class team-management page (OT7). The
 * route shell renders the real page only when the platform `teams` capability is
 * enabled; in local/OSS mode `PlatformOnly` shows the UpgradeCTA and this
 * component is never mounted. It exists purely to keep the
 * `@agent-harbor/platform-contract/team` import seam resolvable in the ABSENT
 * submodule matrix configuration.
 */
export function TeamManagementPage(_props: TeamManagementPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Teams &amp; workspace organization are available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}

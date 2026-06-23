/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Organization Settings page (M13).
 *
 * Organization settings (name/logo/defaults, plus the type-to-confirm deletion
 * saga) are a platform (commercial) feature. The open-dashboard route shell
 * renders the real page ONLY when the platform `teams` capability is enabled
 * (`PlatformOnly`); in local/OSS mode the shell shows the UpgradeCTA instead and
 * this component is never mounted. It exists purely to keep the
 * `@agent-harbor/platform-contract/settings` import seam resolvable when the
 * private `platform/` submodule is absent (so the dashboard builds in the ABSENT
 * matrix configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/settings/`.
 */

import type { JSX } from 'solid-js';
import type { OrgSettingsApi } from '../viewmodel/org-settings-vm';

export type { OrgSettingsApi };

/** Mirrors the commercial `OrgSettingsPageProps` so the seam is type-compatible. */
export interface OrgSettingsPageProps {
  api: OrgSettingsApi;
  orgId: string;
}

export function OrgSettingsPage(_props: OrgSettingsPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Organization settings are available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}

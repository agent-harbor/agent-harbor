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

// ---------------------------------------------------------------------------
// Configuration-System Reform CFG5: org/people/grants editor OSS fallback.
// ---------------------------------------------------------------------------

/**
 * Mirrors the commercial `OrgConfigApi` so the `@agent-harbor/platform-contract/
 * settings` seam stays type-compatible when the private `platform/` submodule is
 * absent. Defined inline (structurally identical to the commercial viewmodel's
 * `OrgConfigApi`) so the OSS stub carries no extra viewmodel file.
 */
export interface OrgConfigFragment {
  org: Record<string, unknown>;
  version: number;
  enforced: string[];
  updatedBy?: string;
  updatedAt?: string;
}

export interface PutOrgConfigFragmentRequest {
  org: Record<string, unknown>;
  expectedVersion?: number;
}

export interface OrgConfigApi {
  getOrgConfigFragment(orgId: string): Promise<OrgConfigFragment>;
  putOrgConfigFragment(
    orgId: string,
    body: PutOrgConfigFragmentRequest,
  ): Promise<OrgConfigFragment>;
}

/** Mirrors the commercial `OrgConfigEditorPageProps` for seam compatibility. */
export interface OrgConfigEditorPageProps {
  api: OrgConfigApi;
  orgId: string;
}

/**
 * OSS fallback for the commercial org/people/grants editor (CFG5). The route
 * shell renders the real editor only when the platform `orgAccess` capability is
 * enabled; in local/OSS mode `PlatformOnly` shows the UpgradeCTA and this
 * component is never mounted. It exists purely to keep the import seam resolvable
 * in the ABSENT-submodule matrix configuration.
 */
export function OrgConfigEditorPage(_props: OrgConfigEditorPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Organization &amp; people management is available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}

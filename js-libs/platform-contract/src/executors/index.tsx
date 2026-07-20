/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial Managed Executors page (M11).
 *
 * Renting managed build executors (provision, start/stop/terminate, live
 * uptime + per-second cost, history) is a platform (commercial) feature. The
 * open-dashboard route shell renders the real page ONLY when the platform
 * `managedExecutors` capability is enabled (`PlatformOnly`); in local/OSS mode
 * the shell shows the UpgradeCTA instead and this component is never mounted. It
 * exists purely to keep the `@agent-harbor/platform-contract/executors` import
 * seam resolvable when the private `platform/` submodule is absent (so the
 * dashboard builds in the ABSENT matrix configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/executors/`.
 */

import type { JSX } from 'solid-js';
import type { ExecutorApi } from '../viewmodel/executors-vm';

export type { ExecutorApi };

/** Mirrors the commercial `ExecutorsPageProps` so the seam is type-compatible. */
export interface ExecutorsPageProps {
  api: ExecutorApi;
  orgId: string;
  managedExecutorsEnabled?: boolean;
  byoExecutorsEnabled?: boolean;
}

export function ExecutorsPage(_props: ExecutorsPageProps): JSX.Element {
  return (
    <div class="flex min-h-[60vh] items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Managed executors are available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}

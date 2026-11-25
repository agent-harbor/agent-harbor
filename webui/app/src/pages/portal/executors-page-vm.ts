/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The executors page's ViewModel (`/portal/executors`, M11; WTA-AREQ4): what
 * the platform's executors page is handed: the executor calls, the viewer's
 * organization, and which executors the deployment offers (managed, bring
 * your own). The page shows when it offers either.
 */

import type { Accessor } from 'solid-js';
import type { ExecutorApi } from '@agent-harbor/platform-contract/executors';

import type { PortalPlatformServices } from './platform-services';

export interface ExecutorsPageVM {
  api: ExecutorApi;
  /** The viewer's organization; empty when they belong to none. */
  orgId: Accessor<string>;
  managedExecutors: Accessor<boolean>;
  byoExecutors: Accessor<boolean>;
  /** Whether the deployment offers executors at all (else the upgrade card). */
  offered: Accessor<boolean>;
}

export function createExecutorsPageVM(
  services: Pick<PortalPlatformServices, 'executors'>,
  options: {
    orgId: Accessor<string>;
    managedExecutors: Accessor<boolean>;
    byoExecutors: Accessor<boolean>;
  },
): ExecutorsPageVM {
  return {
    api: services.executors,
    orgId: options.orgId,
    managedExecutors: options.managedExecutors,
    byoExecutors: options.byoExecutors,
    offered: () => options.managedExecutors() || options.byoExecutors(),
  };
}

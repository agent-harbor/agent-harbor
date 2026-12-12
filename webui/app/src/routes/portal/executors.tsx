/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Managed Executors Page (thin route shell, M11).
 *
 * Gates on the `managedExecutors` platform capability (UpgradeCTA in
 * local/non-platform mode) and, in commercial mode, renders the real
 * `ExecutorsPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/executors` seam (pages/portal/ExecutorsPageView).
 * The shell supplies the executor calls (`usePortalPlatformServices`) and the
 * org id and executor capabilities from the platform context; all executor
 * logic (parallel load, active/history partitioning, provision/start/stop/
 * terminate, live uptime + per-second cost) lives in the commercial component +
 * its viewmodel.
 *
 * This mirrors the M8 billing route-shell idiom exactly; the only difference is
 * the gated capability (`managedExecutors`) and the absence of a Stripe loader.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { ExecutorsPageView } from '~/pages/portal/ExecutorsPageView';
import { createExecutorsPageVM } from '~/pages/portal/executors-page-vm';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';

export default function ExecutorsRoute() {
  const { user, capabilities } = usePlatform();
  const vm = createExecutorsPageVM(usePortalPlatformServices(), {
    orgId: () => user()?.orgId ?? '',
    managedExecutors: () => capabilities().managedExecutors === true,
    byoExecutors: () => capabilities().byoExecutors === true,
  });
  return (
    <>
      <Title>{format(t`Executors - Agent Harbor`)}</Title>
      <ExecutorsPageView vm={vm} />
    </>
  );
}

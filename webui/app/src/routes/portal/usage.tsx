/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Usage page (thin route shell, M9).
 *
 * Two modes, selected by the platform `billing` capability:
 *
 *   - COMMERCIAL (billing capability enabled): renders the real, billing-aware
 *     `EnhancedUsagePage` from the platform submodule via the
 *     `@agent-harbor/platform-contract/usage` seam — seat + executor charts,
 *     per-machine-class / per-project / per-member breakdowns, and CSV export.
 *     The shell supplies the usage calls (`usePortalPlatformServices`) + the org
 *     id resolved from the platform context (pages/portal/UsagePageView); all usage logic (parallel load, chart geometry, CSV/export
 *     formatting) lives in the commercial component + its viewmodel.
 *
 *   - LOCAL / OSS (no billing capability): renders the existing CORE usage view
 *     (`PortalUsageChart` — quota progress bars + stat cards). No platform charts
 *     or billing-aware breakdowns are shown; the enhanced component is never
 *     mounted (and, in the submodule-ABSENT build, the seam resolves to the
 *     contract stub, which is also never rendered).
 *
 * This mirrors the M8 billing route-shell idiom; the only difference is that the
 * non-platform fallback here is the functional core usage view rather than an
 * UpgradeCTA, because basic usage IS available in local mode.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { usePlatform } from '~/contexts/PlatformContext';
import { UsagePageView } from '~/pages/portal/UsagePageView';
import { usePortalPlatformServices } from '~/pages/portal/platform-services-context';
import { createUsagePageVM } from '~/pages/portal/usage-page-vm';

export default function PortalUsagePage() {
  const { user, capabilities } = usePlatform();
  const vm = createUsagePageVM(usePortalPlatformServices().usage, {
    orgId: () => user()?.orgId ?? '',
    billing: () => capabilities().billing === true,
  });
  return (
    <>
      <Title>{format(t`Usage - Agent Harbor Portal`)}</Title>
      <UsagePageView vm={vm} />
    </>
  );
}

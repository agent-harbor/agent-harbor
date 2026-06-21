/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0a verification: `e2e_dashboard_works_without_platform`.
 *
 * Proves the open-source dashboard renders its platform route shells WITHOUT the
 * commercial `@agent-harbor/platform` package — i.e. relying only on the
 * always-present `@agent-harbor/platform-contract` stubs. In local mode (every
 * capability false), each platform route shell must degrade gracefully to the
 * `UpgradeCTA` instead of throwing or 404ing.
 *
 * The companion build-level proof — that the dashboard also *builds* (client +
 * SSR + production packaging) with the platform submodule physically absent —
 * is `scripts/webui-build-matrix.sh` / `just webui-build-matrix` and the
 * `build-matrix` CI job (milestone test
 * `build_matrix_submodule_present_and_absent`). Together they cover both the
 * runtime-degradation and the build-resolution halves of "works without
 * platform".
 */

import { describe, it, expect } from 'vitest';
import { render } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { PlatformProvider } from '~/contexts/PlatformContext';

import TeamRoute from '~/routes/portal/team';
import SubscriptionRoute from '~/routes/portal/subscription';
import BillingRoute from '~/routes/portal/billing';
import SettingsRoute from '~/routes/portal/settings';

// The route shells import pure view-model helpers from
// `@agent-harbor/platform-contract/viewmodel/*`. Those imports must resolve and
// the components must construct without the commercial package, with the
// `PlatformOnly` guard rendering the UpgradeCTA fallback because every
// capability defaults to false (local mode — no /api/v1/platform/capabilities
// override is provided in jsdom, so PlatformContext keeps its all-false
// defaults).

function renderRoute(route: () => unknown) {
  return render(() => (
    <MetaProvider>
      <PlatformProvider>{route() as never}</PlatformProvider>
    </MetaProvider>
  ));
}

describe('e2e_dashboard_works_without_platform', () => {
  it('renders the Team route shell as an UpgradeCTA in local mode (no throw)', () => {
    const { getByText } = renderRoute(() => <TeamRoute />);
    // The UpgradeCTA copy proves graceful degradation rather than a crash.
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
  });

  it('renders the Subscription route shell without the platform package', () => {
    const { getByText } = renderRoute(() => <SubscriptionRoute />);
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
  });

  it('renders the Billing route shell without the platform package', () => {
    const { getByText } = renderRoute(() => <BillingRoute />);
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
  });

  it('renders the Settings route shell without the platform package', () => {
    const { getByText } = renderRoute(() => <SettingsRoute />);
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
  });
});

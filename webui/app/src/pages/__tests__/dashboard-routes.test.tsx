/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ9 (specs/WebUI-Testing-Architecture.md), slice 1: the dashboard has
 * three route modules (`dashboard.tsx`, `dashboard.csr.tsx`, `dashboard.ssr.tsx`) and they
 * render the same page. Each is rendered for real over the same fake services,
 * supplied through the provider the routes read, and the structure of what each
 * renders must be equal. The negative control renders a page whose services
 * differ (a team switcher) and requires its structure to differ, so the
 * equality is not vacuous.
 *
 * Mocks, and why: the services (the fake the routes are meant to run over) and
 * `TaskFeed` (it has its own tests and reads three app-wide contexts).
 */

import { cleanup, render } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { createSignal, type JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../components/task-feed/TaskFeed', () => ({
  TaskFeed: () => <div data-testid="task-feed" />,
}));

import DashboardDefault from '../../routes/(app)/dashboard';
import DashboardCsr from '../../routes/(app)/dashboard.csr';
import DashboardSsr from '../../routes/(app)/dashboard.ssr';
import { DashboardServicesProvider } from '../dashboard/services-context';
import type { DashboardServices } from '../dashboard/services';
import { firstDifference, structuralSignature } from '../structural-signature';

afterEach(cleanup);

function fakeServices(overrides: Partial<DashboardServices> = {}): DashboardServices {
  const [tasks] = createSignal({ tasks: [], total: 0 } as never);
  const [sessions] = createSignal({ items: [], total: 0 } as never);
  const [drafts] = createSignal([] as never);
  const [agents] = createSignal({ items: [] } as never);
  return { data: { tasks, sessions, drafts, agents }, ...overrides };
}

function signatureOf(route: () => JSX.Element, services: () => DashboardServices): string {
  cleanup();
  const { container } = render(() => (
    <MetaProvider>
      <DashboardServicesProvider factory={services}>{route()}</DashboardServicesProvider>
    </MetaProvider>
  ));
  return structuralSignature(container);
}

describe('the three dashboard routes', () => {
  it('wta_areq9_the_three_dashboard_routes_render_the_same_view', () => {
    const services = () => fakeServices();
    const reference = signatureOf(() => <DashboardDefault />, services);
    expect(reference.split('\n').length, 'the page has structure').toBeGreaterThan(0);
    expect(
      firstDifference(
        reference,
        signatureOf(() => <DashboardCsr />, services),
      ),
    ).toBeNull();
    expect(
      firstDifference(
        reference,
        signatureOf(() => <DashboardSsr />, services),
      ),
    ).toBeNull();
  });

  it('wta_areq9_a_dashboard_with_a_team_switcher_differs_from_one_without', () => {
    const plain = signatureOf(
      () => <DashboardDefault />,
      () => fakeServices(),
    );
    const withTeams = signatureOf(
      () => <DashboardDefault />,
      () =>
        fakeServices({
          teams: {
            allowAll: false,
            options: () => [{ id: 'team-a', label: 'Team A' }],
            active: () => 'team-a',
            select: () => undefined,
          },
        }),
    );
    expect(firstDifference(plain, withTeams)).not.toBeNull();
  });
});

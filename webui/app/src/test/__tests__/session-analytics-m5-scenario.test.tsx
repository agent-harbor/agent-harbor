/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M5 — scenario test.
 *
 * `scenario_webui_analytics_screen`: the WebUI Analytics screen renders metrics
 * for a scoped context and re-derives them when the reviewer switches scope
 * tiers. A small harness mirrors the route's data flow (scope signal →
 * `getAnalytics(scope)` → `buildAnalyticsView` → `<AnalyticsScreen>`); the only
 * mocked seam is the analytics network boundary (`getAnalytics`). Rendering runs
 * in jsdom via @solidjs/testing-library, per
 * `docs/contributors/Designing-Automated-Tests.md`.
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, fireEvent, cleanup } from '@solidjs/testing-library';
import { createMemo, createResource, createSignal } from 'solid-js';
import type { AnalyticsRollup, AnalyticsScopeTier } from '@agent-harbor/rest-client';
import { buildAnalyticsView } from '@agent-harbor/webui-shared/viewmodel/analytics-view-vm';
import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';

afterEach(cleanup);

const emptyFootprint = {
  snapshotCount: 0,
  totalNominalBytes: 0,
  totalReclaimableBytes: 0,
  reclaimableReportable: true,
};

// Mocked analytics network boundary: a rollup per scope tier.
const ROLLUPS: Record<AnalyticsScopeTier, AnalyticsRollup> = {
  session: {
    scope: 'session',
    scopeId: 's1',
    counters: [
      { metric: 'prevented_halt', bucket: 'kind=proxy', value: 2 },
      { metric: 'tokens', bucket: 'input', value: 500 },
      { metric: 'tokens', bucket: 'output', value: 120 },
      { metric: 'model_requests', bucket: 'model=claude-opus', value: 3 },
    ],
    samples: [
      {
        metric: 'context_occupancy',
        bucket: 'role=implementation;project=proj-a',
        timestamp: 10,
        value: 0.4,
      },
    ],
    snapshotFootprint: {
      snapshotCount: 4,
      totalNominalBytes: 4 * 1024 * 1024,
      totalReclaimableBytes: 1024 * 1024,
      reclaimableReportable: true,
    },
  },
  project: {
    scope: 'project',
    scopeId: 'proj-a',
    counters: [
      { metric: 'prevented_halt', bucket: 'kind=proxy', value: 5 },
      { metric: 'tokens', bucket: 'input', value: 900 },
    ],
    samples: [
      {
        metric: 'context_occupancy',
        bucket: 'role=implementation;project=proj-a',
        timestamp: 10,
        value: 0.2,
      },
      {
        metric: 'context_occupancy',
        bucket: 'role=research;project=proj-a',
        timestamp: 10,
        value: 0.6,
      },
      {
        metric: 'context_occupancy',
        bucket: 'role=research;project=proj-a',
        timestamp: 350,
        value: 0.8,
      },
    ],
    snapshotFootprint: emptyFootprint,
  },
  global: {
    scope: 'global',
    scopeId: '',
    counters: [{ metric: 'prevented_halt', bucket: 'kind=proxy', value: 12 }],
    samples: [],
    snapshotFootprint: emptyFootprint,
  },
};

const getAnalytics = (scope: AnalyticsScopeTier): Promise<AnalyticsRollup> =>
  Promise.resolve(ROLLUPS[scope]);

/** Harness mirroring the route's data flow with the network boundary mocked. */
function Harness() {
  const [scope, setScope] = createSignal<AnalyticsScopeTier>('session');
  const [rollup] = createResource(scope, s => getAnalytics(s));
  const view = createMemo(() => {
    const r = rollup();
    return r ? buildAnalyticsView(r) : undefined;
  });
  return (
    <>
      {view() ? (
        <AnalyticsScreen
          view={view()!}
          scopes={[
            { tier: 'session', label: 'Session' },
            { tier: 'project', label: 'Project' },
            { tier: 'global', label: 'Global' },
          ]}
          onSelectScope={setScope}
        />
      ) : (
        <div>loading</div>
      )}
    </>
  );
}

describe('scenario_webui_analytics_screen', () => {
  it('renders scoped metrics and re-derives on scope switch', async () => {
    render(() => <Harness />);

    // ---- Session scope: metrics render for the deep-linked session ----
    const screenEl = await screen.findByTestId('analytics-screen');
    expect(screenEl.getAttribute('data-scope')).toBe('session');
    expect(screen.getByTestId('analytics-halts-total').textContent).toBe('2');
    expect(screen.getByTestId('analytics-tokens-total').textContent).toBe('620');
    expect(screen.getByTestId('analytics-models').textContent).toContain('claude-opus');
    // Session heatmap has one role row.
    expect(screen.getByTestId('analytics-heatmap-role-implementation')).toBeTruthy();

    // ---- Switch to Project scope: metrics re-derive ----
    fireEvent.click(screen.getByTestId('analytics-scope-project'));
    await screen.findByTestId('analytics-heatmap-role-research');
    expect(screen.getByTestId('analytics-screen').getAttribute('data-scope')).toBe('project');
    expect(screen.getByTestId('analytics-halts-total').textContent).toBe('5');
    // The project context heatmap is bucketed by agent role (implementation + research).
    expect(screen.getByTestId('analytics-heatmap-role-implementation')).toBeTruthy();
    expect(screen.getByTestId('analytics-heatmap-role-research')).toBeTruthy();

    // ---- Switch to Global scope ----
    fireEvent.click(screen.getByTestId('analytics-scope-global'));
    await screen.findByTestId('analytics-screen');
    // Wait for the global rollup to land.
    await Promise.resolve();
    expect(screen.getByTestId('analytics-halts-total').textContent).toBe('12');
  });
});

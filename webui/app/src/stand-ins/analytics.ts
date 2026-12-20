/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The global Analytics page's stand-in services (WTA-AREQ10): a hand-made
 * rollup that fills every Analytics tile (its figures mean nothing beyond
 * that), a local deployment's capabilities (the experimental plugins on when
 * a plugin panel transport is given), and no viewer.
 */

import type { AnalyticsRollup, AnalyticsScopeTier, Session } from '@agent-harbor/rest-client';

import type { PluginPanelTransport } from '../components/plugins/LivePluginPanels';
import type { AnalyticsServices } from '../pages/analytics/services';
import type { SessionAnalyticsPageServices } from '../pages/session-analytics/services';
import { mockSession } from '../stories/fixtures/task-details';
import { LOCAL_CAPABILITIES } from './capabilities';
import { STAND_IN_LEAF_TABLE } from './halts-popup';

/** HAND-MADE: a global rollup that fills every Analytics tile. */
export const HAND_ROLLUP: AnalyticsRollup = {
  scope: 'global',
  scopeId: 'global',
  counters: [
    // The store's `leaf=<key>` buckets (specs/Prevented-Halts-Metric.md
    // § "Publication of the leaves"); the tile names them from the leaf table.
    { metric: 'prevented_halt', bucket: 'leaf=proxy.rate_limit', value: 9 },
    { metric: 'prevented_halt', bucket: 'leaf=proxy.rotation_limit', value: 4 },
    { metric: 'prevented_halt', bucket: 'leaf=proxy.rotation_auth', value: 1 },
    { metric: 'prevented_halt', bucket: 'leaf=manager.continue', value: 6 },
    { metric: 'prevented_halt', bucket: 'leaf=stall.interactive', value: 2 },
    { metric: 'prevented_halt', bucket: 'leaf=safety.prompt', value: 1 },
    { metric: 'tokens', bucket: 'input', value: 18_420_000 },
    { metric: 'tokens', bucket: 'output', value: 912_000 },
    { metric: 'tokens', bucket: 'cached', value: 11_300_000 },
    { metric: 'model_requests', bucket: 'model=claude-opus', value: 1_284 },
    { metric: 'model_requests', bucket: 'model=claude-sonnet', value: 433 },
    { metric: 'non_idle_ms', bucket: '', value: 31_200_000 },
  ],
  samples: [
    { metric: 'agent_wait_ms', bucket: 'category=model', timestamp: 1, value: 412_000 },
    { metric: 'agent_wait_ms', bucket: 'category=tool', timestamp: 1, value: 96_000 },
    { metric: 'cpu_time_us', bucket: 'command=cargo', timestamp: 1, value: 8_400_000 },
    { metric: 'io_bytes', bucket: 'command=cargo', timestamp: 1, value: 3_100_000 },
    { metric: 'turn_ms', bucket: '', timestamp: 1, value: 41_000 },
    { metric: 'human_response_ms', bucket: '', timestamp: 1, value: 380_000 },
    ...[0.2, 0.45, 0.7, 0.55, 0.3].map((value, i) => ({
      metric: 'context_occupancy',
      bucket: 'role=implementation;project=agent-harbor',
      timestamp: 10 + i,
      value,
    })),
    ...[0.1, 0.25, 0.4].map((value, i) => ({
      metric: 'context_occupancy',
      bucket: 'role=manager;project=agent-harbor',
      timestamp: 10 + i,
      value,
    })),
  ],
  snapshotFootprint: {
    snapshotCount: 212,
    totalNominalBytes: 9_800_000_000,
    totalReclaimableBytes: 2_100_000_000,
    reclaimableReportable: true,
  },
};

const notInStandIn = () => Promise.reject(new Error('Not in the Analytics stand-in.'));

export function createStandInAnalyticsServices(
  options: { rollup?: AnalyticsRollup; pluginPanels?: PluginPanelTransport } = {},
): AnalyticsServices {
  return {
    api: {
      getAnalytics: async () => options.rollup ?? HAND_ROLLUP,
      getPreventedHaltLeaves: async () => STAND_IN_LEAF_TABLE,
      getPlatformAnalytics: notInStandIn,
      getPromptFeed: notInStandIn,
    },
    capabilities: () => ({
      ...LOCAL_CAPABILITIES,
      experimentalPlugins: options.pluginPanels !== undefined,
    }),
    user: () => null,
    ...(options.pluginPanels ? { pluginPanels: options.pluginPanels } : {}),
  };
}

/** HAND-MADE: one session's share of {@link HAND_ROLLUP}. */
export const HAND_SESSION_ROLLUP: AnalyticsRollup = {
  ...HAND_ROLLUP,
  scope: 'session',
  scopeId: mockSession.id,
  counters: HAND_ROLLUP.counters.map(c => ({ ...c, value: Math.round(c.value / 12) })),
  samples: HAND_ROLLUP.samples.filter(s => s.metric !== 'context_occupancy' || s.timestamp < 13),
  snapshotFootprint: {
    snapshotCount: 18,
    totalNominalBytes: 640_000_000,
    totalReclaimableBytes: 120_000_000,
    reclaimableReportable: true,
  },
};

/**
 * The Session Analytics page's stand-in: the task details fixture's session
 * (in a project, unless `projectId` is null) and a rollup per scope tier.
 * `loading` keeps every analytics read pending.
 */
export function createStandInSessionAnalyticsServices(
  options: {
    projectId?: string | null;
    rollups?: Partial<Record<AnalyticsScopeTier, AnalyticsRollup>>;
    loading?: boolean;
  } = {},
): SessionAnalyticsPageServices {
  const projectId = options.projectId === undefined ? 'proj-agent-harbor' : options.projectId;
  const rollups: Record<AnalyticsScopeTier, AnalyticsRollup> = {
    session: HAND_SESSION_ROLLUP,
    project: { ...HAND_ROLLUP, scope: 'project', scopeId: projectId ?? '' },
    global: HAND_ROLLUP,
    ...options.rollups,
  };
  return {
    api: {
      getSession: async id => {
        const { projectId: _ignored, ...session } = mockSession as Session;
        return { ...session, id, ...(projectId ? { projectId } : {}) };
      },
      getAnalytics: query =>
        options.loading ? new Promise(() => undefined) : Promise.resolve(rollups[query.scope]),
      getPreventedHaltLeaves: async () => STAND_IN_LEAF_TABLE,
    },
  };
}

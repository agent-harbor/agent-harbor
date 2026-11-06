/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The promotion panel on the Analytics screen as the route lays it out
 * (`routes/(app)/analytics/index.tsx`): the real `AnalyticsScreen` tiles, then
 * the plugin-panel section of `LivePluginPanels` with the panel's box. The
 * tiles are the reference the panel must look like it belongs with (PMON-P1
 * round 2); without a `state` only the tiles are drawn.
 *
 * The tiles' figures are HAND-MADE (an Analytics rollup with no meaning beyond
 * filling the tiles); the panel is the plugin's own `renderWeb` frame, as in
 * PromotionPanelBox.
 */

import { Show } from 'solid-js';
import type { AnalyticsRollup } from '@agent-harbor/rest-client';
import { AnalyticsScreen } from '@agent-harbor/webui-shared/components/analytics/AnalyticsScreen';
import { buildAnalyticsView } from '~/viewmodel/analytics-view-vm';
import { PromotionPanelGrid, type PromotionPanelBoxProps } from './PromotionPanelBox';

/** HAND-MADE: a global rollup that fills every Analytics tile. */
const HAND_ROLLUP: AnalyticsRollup = {
  scope: 'global',
  scopeId: 'global',
  counters: [
    { metric: 'prevented_halt', bucket: 'kind=proxy', value: 14 },
    { metric: 'prevented_halt', bucket: 'kind=manager', value: 6 },
    { metric: 'prevented_halt', bucket: 'kind=permission', value: 3 },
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

export type PromotionInContextProps = Partial<PromotionPanelBoxProps>;

export function PromotionInContext(props: PromotionInContextProps) {
  return (
    <div class="flex min-h-screen flex-col bg-surface-page text-primary">
      <AnalyticsScreen
        view={buildAnalyticsView(HAND_ROLLUP)}
        scopes={[{ tier: 'global', label: 'Global' }]}
        onSelectScope={() => undefined}
      />
      <Show when={props.state}>
        {state => (
          // LivePluginPanels' section (its scope tabs need the frame stream, so
          // they are left out).
          <section class="flex flex-col gap-3 px-6 pb-6" data-testid="plugin-panels">
            <PromotionPanelGrid state={state()} {...(props.span ? { span: props.span } : {})} />
          </section>
        )}
      </Show>
    </div>
  );
}

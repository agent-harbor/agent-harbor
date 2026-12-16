// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Synthetic cloud-fit panel states for the render, inbox and story tests,
 * built through the plugin's own pipeline (records -> store points -> views
 * -> rows) from `fixtures/cloud-fit-monitor/`, so a state here is one the
 * worker could have built. Every name and figure is synthetic.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { DEFAULT_TIERS } from '../plugins/cloud-fit-monitor/fit.mjs';
import { parseSpool, type MeasurementRecord } from '../plugins/cloud-fit-monitor/records.mjs';
import {
  buildViews,
  recordToPoints,
  unmeasuredView,
  type RepoView,
  type StoredPoint,
} from '../plugins/cloud-fit-monitor/store.mjs';
import { panelState, rowOf, type PanelState } from '../plugins/cloud-fit-monitor/panel-state.mjs';
import type { TipRead } from '../plugins/cloud-fit-monitor/freshness.mjs';

const FIXTURES = fileURLToPath(new URL('./fixtures/cloud-fit-monitor/', import.meta.url));

/** The time the synthetic states are built at. */
export const NOW = Date.parse('2026-12-16T00:00:00Z');

export const SETTINGS = {
  tiers: DEFAULT_TIERS,
  headroom: 10,
  staleAfterMs: 14 * 86_400_000,
  staleAfterCommits: 50,
  regressionPct: 10,
};

/** Every fixture record: the baseline, the native records and the metrics lines. */
export function fixtureRecords(): MeasurementRecord[] {
  return ['baseline-synthetic.json', 'measurements.jsonl', 'metrics.jsonl'].flatMap(
    name => parseSpool(readFileSync(`${FIXTURES}${name}`, 'utf8'), NOW).records,
  );
}

/** The views of some records, through the store's points. */
export function viewsOf(records: MeasurementRecord[]): Map<string, RepoView> {
  const bySeries = new Map<string, StoredPoint[]>();
  for (const r of records) {
    for (const [series, points] of recordToPoints(r)) {
      bySeries.set(series, [...(bySeries.get(series) ?? []), ...points]);
    }
  }
  return buildViews(bySeries);
}

/**
 * The fixture workspace as a panel state: the fixture records, plus one
 * repository listed but never measured, with `delta-docs` 60 commits behind
 * its branch tip (stale) unless `tips` says otherwise.
 */
export function workspaceState(
  init: Partial<PanelState> = {},
  tips: Record<string, TipRead | null> = {
    'delta-docs': {
      branch: 'main',
      behind: new Map([
        ['e'.repeat(40), 60],
        ['f'.repeat(40), 1],
      ]),
    },
  },
): PanelState {
  const views = [...viewsOf(fixtureRecords()).values()];
  views.push(unmeasuredView('omega-new', 'https://github.com/example/omega-new'));
  const rows = views.map(v => rowOf(v, tips[v.key] ?? null, SETTINGS, NOW));
  return panelState({
    tiers: DEFAULT_TIERS,
    targetTiers: ['claude-code-web'],
    rows,
    refreshedAt: new Date(NOW).toISOString(),
    nextRefreshAt: new Date(NOW + 5 * 60_000).toISOString(),
    ingest: { files: 3, records: 8, rejected: 9, at: new Date(NOW).toISOString() },
    ...init,
  });
}

/** An empty, ready state (nothing measured, nothing listed). */
export function emptyState(): PanelState {
  return panelState({ tiers: DEFAULT_TIERS, refreshedAt: new Date(NOW).toISOString() });
}

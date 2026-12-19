/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Synthetic panel states for the cloud-fit monitor's stories (CFM-P1,
 * milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org). They are
 * built through the plugin's own modules (records -> store points -> views ->
 * rows) from the synthetic fixture files the plugin's tests use
 * (js-libs/plugin-host/tests/fixtures/cloud-fit-monitor/, see its README).
 * No name or figure here is real. The stories only choose which state to show.
 */

import baselineText from '../../../../../js-libs/plugin-host/tests/fixtures/cloud-fit-monitor/baseline-synthetic.json?raw';
import measurementsText from '../../../../../js-libs/plugin-host/tests/fixtures/cloud-fit-monitor/measurements.jsonl?raw';
import metricsText from '../../../../../js-libs/plugin-host/tests/fixtures/cloud-fit-monitor/metrics.jsonl?raw';
import closuresText from '../../../../../js-libs/plugin-host/tests/fixtures/cloud-fit-monitor/closures-synthetic.json?raw';
import { parseClosures } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/overlap.mjs';
import { DEFAULT_TIERS } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/fit.mjs';
import { parseSpool } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/records.mjs';
import {
  buildViews,
  recordToPoints,
  unmeasuredView,
  type StoredPoint,
} from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/store.mjs';
import {
  panelState,
  reduceEvent,
  rowOf,
  type PanelState,
} from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/panel-state.mjs';
import type { TipRead } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/freshness.mjs';

export type { PanelState };

/** The time the states are built at. */
export const NOW = Date.parse('2026-12-16T00:00:00Z');

const SETTINGS = {
  tiers: DEFAULT_TIERS,
  headroom: 10,
  staleAfterMs: 14 * 86_400_000,
  staleAfterCommits: 50,
  regressionPct: 10,
};

/** `delta-docs`'s older figure is 60 commits behind its branch: stale. */
const TIPS: Record<string, TipRead> = {
  'delta-docs': {
    branch: 'main',
    behind: new Map([
      ['e'.repeat(40), 60],
      ['f'.repeat(40), 1],
    ]),
  },
};

function workspace(nowMs: number, init: Partial<PanelState> = {}): PanelState {
  const records = [baselineText, measurementsText, metricsText].flatMap(
    t => parseSpool(t, NOW).records,
  );
  const bySeries = new Map<string, StoredPoint[]>();
  for (const r of records) {
    for (const [series, points] of recordToPoints(r)) {
      bySeries.set(series, [...(bySeries.get(series) ?? []), ...points]);
    }
  }
  const views = [
    ...buildViews(bySeries).values(),
    unmeasuredView('omega-new', 'https://github.com/example/omega-new'),
  ];
  return panelState({
    tiers: DEFAULT_TIERS,
    targetTiers: ['claude-code-web'],
    rows: views.map(v => rowOf(v, TIPS[v.key] ?? null, SETTINGS, nowMs)),
    refreshedAt: new Date(nowMs).toISOString(),
    nextRefreshAt: new Date(nowMs + 5 * 60_000).toISOString(),
    ingest: { files: 3, records: 8, rejected: 9, at: new Date(nowMs).toISOString() },
    closures: parseClosures(JSON.parse(closuresText), NOW).closures,
    ...init,
  });
}

const act = (s: PanelState, name: string) => reduceEvent(s, { type: 'action', name }) ?? s;

/** The synthetic workspace, Claude Code Web selected (its target tier). */
export const SYNTHETIC = workspace(NOW);
/** The same, Cursor Cloud selected: the large repository's disk fits there. */
export const SYNTHETIC_CURSOR = act(SYNTHETIC, 'tier:cursor-cloud');
/** Filtered to the repositories whose data is incomplete. */
export const SYNTHETIC_INCOMPLETE = act(SYNTHETIC, 'verdict:incomplete');
/** Sorted by bundle size, largest first. */
export const SYNTHETIC_BY_BUNDLE = act(SYNTHETIC, 'sort:bundle');
/** One repository expanded: figures with provenance, the regression, the stale reason. */
export const SYNTHETIC_EXPANDED = act(SYNTHETIC, 'expand:delta-docs');
/**
 * The develop set of `alpha-service` on Codex Plus (8 GiB disk): `beta-lib`
 * checked (it adds 1.87 GiB and takes the repository into the headroom
 * margin), `gamma-app` unchecked (436 MiB more, since the set already holds
 * its rust), `delta-docs` small, `omega-new` with no closure recorded.
 */
export const SYNTHETIC_DEVSET = act(
  act(act(SYNTHETIC, 'tier:codex-plus'), 'expand:main:alpha-service'),
  'devset:main:alpha-service|main:beta-lib',
);
/** A repository with no dev shell closure recorded expanded: how to record one. */
export const SYNTHETIC_DEVSET_MISSING = act(SYNTHETIC, 'expand:zeta-tool');
/** The same workspace a month later: every measured repository is stale. */
export const SYNTHETIC_MONTH_LATER = workspace(NOW + 30 * 86_400_000);
/** Nothing measured yet. */
export const EMPTY = panelState({ tiers: DEFAULT_TIERS, refreshedAt: new Date(NOW).toISOString() });
/** The first read in flight. */
export const LOADING = panelState({ tiers: DEFAULT_TIERS, status: 'loading' });
/** A failed read of the series, the last rows kept. */
export const ERROR = workspace(NOW, {
  status: 'error',
  message:
    'Reading the measurements failed: the host could not read or write the series. Showing the last refresh.',
});

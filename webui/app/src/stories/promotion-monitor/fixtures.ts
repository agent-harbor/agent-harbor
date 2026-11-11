/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fixture states for the promotion-monitor prototypes (PMON-P1,
 * milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * The REAL state is the operator's `promotion-status --json` snapshot of the
 * 2026-11-04 campaign (83 repositories, nine phases), turned into a panel
 * state by the plugin's own adapter. Every other state is HAND-MADE, for a case
 * no capture shows, and is named `HAND_*` and labelled "Hand-made" in its
 * story. The plugin's modules are imported, never re-implemented: the stories
 * only choose which state to show.
 */

import snapshotText from '../../../../../js-libs/plugin-host/tests/fixtures/promotion-monitor/promotion-status-2026-11-04.json?raw';
import closedUnmergedText from '../../../../../js-libs/plugin-host/tests/fixtures/promotion-monitor/derived/pr-closed-unmerged.json?raw';
import { classify } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/phases.mjs';
import {
  fromPromotionStatus,
  panelState,
  withFilter,
  withSessions,
  type PanelState,
  type Row,
} from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/panel-state.mjs';

export type { PanelState, Row };

/**
 * The snapshot records no capture time; this is the input file's modification
 * time, which the branch ages confirm (see the fixture's README.md).
 */
export const SNAPSHOT_REFRESHED_AT = '2026-11-04T21:17:00Z';

/** A fresh parse each call, so a hand-made state may edit its copy. */
function snapshot(): { server: string; repos: Record<string, unknown>[] } {
  return JSON.parse(snapshotText) as { server: string; repos: Record<string, unknown>[] };
}

/** REAL: the 2026-11-04 snapshot as it is. */
export const REAL: PanelState = fromPromotionStatus(snapshot(), {
  refreshedAt: SNAPSHOT_REFRESHED_AT,
});

/** REAL, filtered to the red pull requests (the phase chip pressed). */
export const REAL_FILTERED_PR_RED: PanelState = withFilter(REAL, 'pr-red');

/**
 * REAL, filtered to the green pull requests: the two passing-checks rows of
 * the snapshot (codetracer-php-recorder, nix-blockchain-development), which
 * sit below the first screen in urgency order.
 */
export const REAL_FILTERED_PR_GREEN: PanelState = withFilter(REAL, 'pr-green');

/** HAND-MADE: no repository configured (what the plugin shows today). */
export const HAND_EMPTY: PanelState = panelState({ message: 'No repositories configured.' });

/** HAND-MADE: the first read is in flight. */
export const HAND_LOADING: PanelState = panelState({ status: 'loading', hubName: 'macbook-2012' });

/** HAND-MADE: GitHub refused the read. */
export const HAND_FORGE_ERROR: PanelState = panelState({
  status: 'forge-error',
  message: 'Reading GitHub failed: HTTP 401 Bad credentials',
  hubName: 'macbook-2012',
  refreshedAt: null,
});

/** HAND-MADE: the forge read worked, the hub did not; the real rows. */
export const HAND_HUB_UNREACHABLE: PanelState = { ...REAL, hub: 'unreachable' };

/**
 * HAND-MADE: 166 repositories, the real 83 twice (the copy suffixed `-b`), to
 * show how the panel holds a campaign larger than the real one.
 */
export const HAND_OVERFLOW: PanelState = panelState({
  rows: [...REAL.rows, ...REAL.rows.map(r => ({ ...r, repo: `${r.repo}-b` }))],
  refreshedAt: SNAPSHOT_REFRESHED_AT,
  hubName: 'macbook-2012',
});

/**
 * HAND-MADE: the real snapshot with two campaign sessions found on the hub
 * (no real session was; every one is "not on hub"): the GuiAssert window waits
 * for input, the recorders window works.
 */
export const HAND_SESSIONS_ON_HUB: PanelState = (() => {
  const snap = snapshot();
  for (const r of snap.repos) {
    const s = r['session'] as Record<string, unknown> | null;
    if (s?.['window'] === 'promote-gui-assert@promotions') {
      Object.assign(s, { id: '3f9c2a71', awaitingInput: true, idleHours: 9.1 });
    } else if (s?.['window'] === 'promote-recorders@promotions') {
      Object.assign(s, { id: '8d04be56', awaitingInput: false, idleHours: 0.2 });
    }
  }
  return fromPromotionStatus(snap, { refreshedAt: SNAPSHOT_REFRESHED_AT });
})();

/**
 * DERIVED (PMON-M1's one-field edit, no capture has the phase): nim-libvterm
 * with PR #12 closed unmerged, classified from its GraphQL facts by the
 * plugin's `classify`.
 */
export const DERIVED_CLOSED_UNMERGED: PanelState = (() => {
  const d = JSON.parse(closedUnmergedText) as {
    repo: string;
    capturedAt: string;
    response: { data: { r0: unknown } };
  };
  const row = classify(d.repo, d.response.data.r0, Date.parse(d.capturedAt)) as Row;
  return panelState({
    rows: withSessions([row], new Map()),
    refreshedAt: d.capturedAt,
  });
})();

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Freshness and regressions (specs/Workspace-Cloud-Fit-Monitor.md
 * § Freshness, § Regressions; CFM-AREQ3).
 *
 * A repository's freshness is judged on its oldest contributing record (the
 * record of its oldest current figure): one stale figure makes the row stale.
 * When the branch tip was read, the number of commits each contributing commit
 * is behind decides; otherwise the age alone does, and the row says the tip
 * was not read. Two current figures that name different environment digests
 * also make it stale: a passive update saw a dependency change the older
 * figures predate.
 *
 * Pure: the caller (`index.mjs`) reads the tips and passes them in.
 */

/**
 * @typedef {import('./store.mjs').RepoView} RepoView
 * @typedef {import('./store.mjs').FigurePoint} FigurePoint
 * @typedef {'fresh' | 'stale' | 'unmeasured'} FreshnessState
 * @typedef {{
 *   branch: string,
 *   behind: ReadonlyMap<string, number | null>,
 * }} TipRead
 *   How far each commit (full id) is behind `branch`'s tip: a number, or null
 *   when the fetcher does not know the commit.
 * @typedef {{
 *   state: FreshnessState,
 *   reasons: string[],
 *   behind: number | null,
 *   oldestAt: number | null,
 *   tipRead: boolean,
 *   branch: string | null,
 * }} Freshness
 *   `behind` is the most commits any contributing commit is behind (null when
 *   not read); `oldestAt` the oldest contributing measurement time.
 * @typedef {{ staleAfterMs: number, staleAfterCommits: number }} FreshnessSettings
 * @typedef {{
 *   figure: string,
 *   from: number,
 *   to: number,
 *   fromCommit: string,
 *   toCommit: string,
 *   pct: number,
 * }} Regression
 */

/** The states, in the order the panel counts them. */
export const FRESHNESS = Object.freeze(['stale', 'unmeasured', 'fresh']);

/** A full commit id: what `repositories.compare` accepts as a head. */
export const FULL_COMMIT_RE = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;

/**
 * The full commits of a view's current figures (the heads to compare).
 *
 * @param {RepoView} v
 * @returns {string[]}
 */
export function contributingCommits(v) {
  return [...new Set(Object.values(v.figures).map(p => p.commit))].filter(c => FULL_COMMIT_RE.test(c));
}

/**
 * @param {number} ms
 */
function days(ms) {
  const d = ms / 86_400_000;
  return d < 1 ? `${Math.max(0, Math.round(d * 24))} h` : `${Math.round(d)} d`;
}

/**
 * Classify one repository.
 *
 * @param {RepoView} v
 * @param {TipRead | null} tip
 * @param {FreshnessSettings} settings
 * @param {number} nowMs
 * @returns {Freshness}
 */
export function classifyFreshness(v, tip, settings, nowMs) {
  const points = Object.values(v.figures);
  if (points.length === 0) {
    return { state: 'unmeasured', reasons: ['never measured'], behind: null, oldestAt: null, tipRead: false, branch: tip?.branch ?? null };
  }
  const oldestAt = Math.min(...points.map(p => p.measuredAt));
  /** @type {string[]} */
  const reasons = [];
  const age = nowMs - oldestAt;
  if (age > settings.staleAfterMs) reasons.push(`measured ${days(age)} ago`);

  /** @type {number | null} */
  let behind = null;
  let tipRead = false;
  if (tip) {
    const known = points
      .map(p => tip.behind.get(p.commit))
      .filter(/** @returns {n is number} */ n => typeof n === 'number');
    if (known.length > 0) {
      tipRead = true;
      behind = Math.max(...known);
      if (behind > settings.staleAfterCommits) reasons.push(`${behind} commits behind ${tip.branch}`);
    }
  }
  const digests = new Set(points.map(p => p.envDigest).filter(Boolean));
  if (digests.size > 1) reasons.push('the environment changed since an older figure');
  return {
    state: reasons.length > 0 ? 'stale' : 'fresh',
    reasons,
    behind,
    oldestAt,
    tipRead,
    branch: tip?.branch ?? null,
  };
}

/**
 * The figures whose newest point grew by at least `thresholdPct` percent over
 * the newest point measured at another, earlier commit.
 *
 * @param {RepoView} v
 * @param {number} thresholdPct
 * @returns {Regression[]}
 */
export function regressions(v, thresholdPct) {
  /** @type {Regression[]} */
  const out = [];
  for (const [figure, history] of Object.entries(v.history)) {
    const newest = history[history.length - 1];
    if (!newest) continue;
    const earlier = [...history]
      .reverse()
      .find(p => p.commit !== newest.commit && p.measuredAt < newest.measuredAt);
    if (!earlier || earlier.value <= 0) continue;
    const pct = ((newest.value - earlier.value) / earlier.value) * 100;
    if (pct >= thresholdPct) {
      out.push({
        figure,
        from: earlier.value,
        to: newest.value,
        fromCommit: earlier.commit,
        toCommit: newest.commit,
        pct,
      });
    }
  }
  return out.sort((a, b) => b.pct - a.pct);
}

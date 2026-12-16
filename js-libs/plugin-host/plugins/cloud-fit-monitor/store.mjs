// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Measurement records in the plugin's time series, and back
 * (specs/Workspace-Cloud-Fit-Monitor.md § Store).
 *
 * One series per figure, `cfm.<group>.<name>`, and `cfm.measurement` for each
 * record's metadata (value 1). Every point's `ts` is the record's
 * `measuredAt`, and its labels name the repository (`repo`, `scope`), the
 * `commit`, the `provenance`, and when known `url`, `branch` and `envDigest`.
 * A memory figure's point also carries `testsRan` when the record said.
 *
 * A repository's view is, per figure, the newest point and up to
 * {@link HISTORY} earlier ones (for regressions). Pure: the caller does the
 * queries (`index.mjs`) and passes their answers in.
 */

import { FIGURES, repoKey } from './records.mjs';

/** The metadata series. */
export const META_SERIES = 'cfm.measurement';

/** The points per figure and repository a view keeps (newest last). */
export const HISTORY = 10;

/** The longest `bottlenecks` label value (the host's label limit). */
const MAX_LABEL_BYTES = 256;

/** @param {string} figure */
export const seriesOf = figure => `cfm.${figure}`;

/**
 * @typedef {import('./records.mjs').MeasurementRecord} MeasurementRecord
 * @typedef {import('./records.mjs').Provenance} Provenance
 * @typedef {{ ts: number, value: number, unit?: string, labels: Record<string, string> }} StoredPoint
 * @typedef {{
 *   value: number,
 *   commit: string,
 *   measuredAt: number,
 *   provenance: Provenance,
 *   envDigest?: string,
 *   testsRan?: boolean,
 * }} FigurePoint
 * @typedef {{
 *   commit: string,
 *   measuredAt: number,
 *   provenance: Provenance,
 *   status: import('./records.mjs').RecordStatus,
 *   bottlenecks: import('./records.mjs').Bottleneck[],
 *   host?: string,
 *   tool?: string,
 * }} MetaPoint
 * @typedef {{
 *   key: string,
 *   repo: string,
 *   scope: string,
 *   url?: string,
 *   branch?: string,
 *   figures: Record<string, FigurePoint>,
 *   history: Record<string, FigurePoint[]>,
 *   meta: MetaPoint | null,
 * }} RepoView
 */

/** The labels every point of a record carries. @param {MeasurementRecord} r */
function baseLabels(r) {
  return {
    repo: r.repo,
    scope: r.scope,
    commit: r.commit,
    provenance: r.provenance,
    ...(r.url ? { url: r.url } : {}),
    ...(r.branch ? { branch: r.branch } : {}),
    ...(r.envDigest ? { envDigest: r.envDigest } : {}),
  };
}

/**
 * The bottlenecks as one label value that fits the host's limit: as many as
 * fit, largest first, as JSON.
 *
 * @param {MeasurementRecord['bottlenecks']} list
 */
function bottlenecksLabel(list) {
  const sorted = [...list].sort((a, b) => b.bytes - a.bytes);
  for (let n = sorted.length; n > 0; n--) {
    const text = JSON.stringify(sorted.slice(0, n).map(b => [b.dimension, b.label, b.bytes]));
    if (new TextEncoder().encode(text).length <= MAX_LABEL_BYTES) return text;
  }
  return '';
}

/**
 * The appends one record becomes: series name -> points.
 *
 * @param {MeasurementRecord} r
 * @returns {Map<string, StoredPoint[]>}
 */
export function recordToPoints(r) {
  /** @type {Map<string, StoredPoint[]>} */
  const out = new Map();
  const labels = baseLabels(r);
  for (const [figure, value] of Object.entries(r.figures)) {
    const extra =
      figure.startsWith('memory.') && typeof r.status.testsRan === 'boolean'
        ? { testsRan: String(r.status.testsRan) }
        : {};
    out.set(seriesOf(figure), [{ ts: r.measuredAt, value, unit: 'bytes', labels: { ...labels, ...extra } }]);
  }
  /** @type {Record<string, string>} */
  const meta = { ...labels };
  for (const [k, v] of Object.entries(r.status)) meta[k] = String(v);
  const b = bottlenecksLabel(r.bottlenecks);
  if (b) meta.bottlenecks = b;
  if (r.host) meta.host = r.host;
  if (r.tool) meta.tool = r.tool;
  out.set(META_SERIES, [{ ts: r.measuredAt, value: 1, labels: meta }]);
  return out;
}

/** @param {string | undefined} v @returns {boolean | undefined} */
const bool = v => (v === 'true' ? true : v === 'false' ? false : undefined);

/** @param {StoredPoint} p @returns {FigurePoint} */
function figurePoint(p) {
  const testsRan = bool(p.labels.testsRan);
  return {
    value: p.value,
    commit: p.labels.commit ?? '',
    measuredAt: p.ts,
    provenance: /** @type {Provenance} */ (p.labels.provenance ?? 'manual'),
    ...(p.labels.envDigest ? { envDigest: p.labels.envDigest } : {}),
    ...(testsRan !== undefined ? { testsRan } : {}),
  };
}

/** @param {string | undefined} text */
function parseBottlenecks(text) {
  if (!text) return [];
  try {
    const list = JSON.parse(text);
    if (!Array.isArray(list)) return [];
    return list
      .filter(x => Array.isArray(x) && (x[0] === 'disk' || x[0] === 'memory') && typeof x[1] === 'string' && Number.isSafeInteger(x[2]))
      .map(x => ({ dimension: x[0], label: x[1], bytes: x[2] }));
  } catch {
    return [];
  }
}

/**
 * Build the views from the query answers: `bySeries` maps a series name to its
 * points (any order; each the answer of `latestBy: ['repo', 'scope']` with
 * `perGroup` up to {@link HISTORY}).
 *
 * @param {ReadonlyMap<string, readonly StoredPoint[]>} bySeries
 * @returns {Map<string, RepoView>}
 */
export function buildViews(bySeries) {
  /** @type {Map<string, RepoView>} */
  const views = new Map();
  /** Newest ts at which a view learned its url/branch, so the newest wins. */
  const urlAt = new Map();
  const viewOf = (/** @type {StoredPoint} */ p) => {
    const repo = p.labels.repo ?? '';
    const scope = p.labels.scope ?? '';
    const key = repoKey({ repo, scope });
    let v = views.get(key);
    if (!v) {
      v = { key, repo, scope, figures: {}, history: {}, meta: null };
      views.set(key, v);
    }
    if ((p.labels.url || p.labels.branch) && p.ts >= (urlAt.get(key) ?? -Infinity)) {
      urlAt.set(key, p.ts);
      if (p.labels.url) v.url = p.labels.url;
      if (p.labels.branch) v.branch = p.labels.branch;
    }
    return v;
  };
  const byTime = (/** @type {readonly StoredPoint[]} */ ps) => [...ps].sort((a, b) => a.ts - b.ts);
  for (const figure of FIGURES) {
    for (const p of byTime(bySeries.get(seriesOf(figure)) ?? [])) {
      if (!p.labels.repo) continue;
      const v = viewOf(p);
      const fp = figurePoint(p);
      (v.history[figure] ??= []).push(fp);
      if (v.history[figure].length > HISTORY) v.history[figure].shift();
      v.figures[figure] = fp;
    }
  }
  for (const p of byTime(bySeries.get(META_SERIES) ?? [])) {
    if (!p.labels.repo) continue;
    const v = viewOf(p);
    /** @type {import('./records.mjs').RecordStatus} */
    const status = {};
    for (const k of /** @type {const} */ (['buildOk', 'testsRan', 'testsPassed'])) {
      const b = bool(p.labels[k]);
      if (b !== undefined) status[k] = b;
    }
    v.meta = {
      commit: p.labels.commit ?? '',
      measuredAt: p.ts,
      provenance: /** @type {Provenance} */ (p.labels.provenance ?? 'manual'),
      status,
      bottlenecks: parseBottlenecks(p.labels.bottlenecks),
      ...(p.labels.host ? { host: p.labels.host } : {}),
      ...(p.labels.tool ? { tool: p.labels.tool } : {}),
    };
  }
  return views;
}

/**
 * A view's current figures as plain numbers, for `fit.mjs`.
 *
 * @param {RepoView} v
 * @returns {Record<string, number>}
 */
export function figureValues(v) {
  /** @type {Record<string, number>} */
  const out = {};
  for (const [k, p] of Object.entries(v.figures)) out[k] = p.value;
  return out;
}

/**
 * Whether the tests ran to a verdict for the current test-memory figure: its
 * own `testsRan` label, else the newest metadata's.
 *
 * @param {RepoView} v
 * @returns {{ testsRan?: boolean }}
 */
export function memoryStatus(v) {
  const own = v.figures['memory.testPeak']?.testsRan;
  if (own !== undefined) return { testsRan: own };
  const meta = v.meta?.status.testsRan;
  return meta !== undefined ? { testsRan: meta } : {};
}

/**
 * An empty view for a repository the options list but nothing measured.
 *
 * @param {string} repo
 * @param {string} url
 * @returns {RepoView}
 */
export function unmeasuredView(repo, url) {
  return { key: repo, repo, scope: '', url, figures: {}, history: {}, meta: null };
}

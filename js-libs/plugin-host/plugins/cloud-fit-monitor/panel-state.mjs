// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The cloud-fit panel's state: one row per repository (its current figures,
 * freshness, verdict per tier and regressions), what the panel says about the
 * reads that produced them, and the viewer's choices (selected tier, filters,
 * search, sort, expanded row). specs/Workspace-Cloud-Fit-Monitor.md § Panel.
 *
 * Pure: the renderers (`render-web.mjs`, `render-tui.mjs`) and the inbox
 * conditions (`inbox-items.mjs`) take a state and return text, so the worker,
 * the tests and the WebUI stories share them unchanged.
 */

import { DEFAULT_HEADROOM, VERDICTS, diskNeed, fitAll, fitFor, memoryNeed } from './fit.mjs';
import { FRESHNESS, classifyFreshness, regressions } from './freshness.mjs';
import { figureValues, memoryStatus } from './store.mjs';
import { RENT_HOURS, RENT_VMS, clampInput } from './pricing.mjs';
import { candidates, emptyClosures, figuresWithDevelopSet, overlapFor } from './overlap.mjs';

/**
 * @typedef {import('./fit.mjs').Tier} Tier
 * @typedef {import('./fit.mjs').Verdict} Verdict
 * @typedef {import('./fit.mjs').FitResult} FitResult
 * @typedef {import('./freshness.mjs').Freshness} Freshness
 * @typedef {import('./freshness.mjs').FreshnessState} FreshnessState
 * @typedef {import('./freshness.mjs').Regression} Regression
 * @typedef {import('./freshness.mjs').TipRead} TipRead
 * @typedef {import('./store.mjs').RepoView} RepoView
 * @typedef {import('./store.mjs').FigurePoint} FigurePoint
 * @typedef {{
 *   key: string,
 *   repo: string,
 *   scope: string,
 *   url?: string,
 *   branch?: string,
 *   figures: Record<string, FigurePoint>,
 *   meta: import('./store.mjs').MetaPoint | null,
 *   freshness: Freshness,
 *   fits: FitResult[],
 *   regressions: Regression[],
 * }} Row
 * @typedef {'verdict' | 'repo' | 'bundle' | 'disk' | 'memory' | 'freshness'} SortKey
 * @typedef {'ready' | 'loading' | 'error'} PanelStatus
 * @typedef {{ files: number, records: number, rejected: number, at: string }} IngestNote
 * @typedef {{
 *   status: PanelStatus,
 *   rows: Row[],
 *   tiers: readonly Tier[],
 *   targetTiers: string[],
 *   tier: string,
 *   verdict: Verdict | null,
 *   fresh: FreshnessState | null,
 *   search: string,
 *   sort: { key: SortKey, dir: 'asc' | 'desc' },
 *   expanded: string | null,
 *   limit: number,
 *   rentHours: number,
 *   rentVms: number,
 *   headroom: number,
 *   closures: import('./overlap.mjs').ClosureSet,
 *   devSets: Readonly<Record<string, readonly string[]>>,
 *   refreshedAt: string | null,
 *   nextRefreshAt: string | null,
 *   message: string | null,
 *   ingest: IngestNote | null,
 * }} PanelState
 *   `closures`: the develop-set closures (`overlap.mjs`), read by the worker
 *   and never rendered whole; `devSets`: per row key, the sibling keys the
 *   viewer checked into its develop set.
 */

export const SORT_KEYS = Object.freeze(['verdict', 'repo', 'bundle', 'disk', 'memory', 'freshness']);

/** The longest search text kept (characters). */
export const MAX_SEARCH = 128;

/**
 * How many rows the web table draws at first, and how many more each "show
 * more" adds: a bound on the frame's size (the host's per-frame budget,
 * specs/Plugin-Framework.md § Trust and Security Model, "Resource budgets"),
 * whatever the workspace's size. Filters and the search reach the rest.
 */
export const PAGE_ROWS = 100;

/** The `data-ah-action` prefixes the web frame emits and {@link reduceEvent} reads. */
export const ACTIONS = Object.freeze({
  tier: 'tier',
  verdict: 'verdict',
  fresh: 'fresh',
  sort: 'sort',
  expand: 'expand',
  /** `more:all`: draw {@link PAGE_ROWS} more rows */
  more: 'more',
  /** `devset:<row key>|<sibling key>`: check or uncheck a sibling in the row's develop set */
  devset: 'devset',
});

/** Separates the row key from the sibling key in a `devset` action (in neither key). */
export const DEVSET_SEP = '|';

/** The `data-ah-model` of the search box. */
export const SEARCH_MODEL = 'search';

/** The rental calculator's inputs: hours a day and concurrent VMs (`data-ah-model`). */
export const RENT_HOURS_MODEL = 'rent-hours';
export const RENT_VMS_MODEL = 'rent-vms';

/**
 * Each verdict's tone: one of the UI kit's nine states
 * (specs/Design-System/UI-Kit.md § Tones), written as `ah-tone-<state>` on the
 * web and as the same `ah-tui-kit` tone in the TUI. `queued` is a verdict
 * still waiting for a measurement, `skipped` one with no figure.
 */
export const VERDICT_TONE = Object.freeze({
  'does-not-fit': 'error',
  'fits-with-tuning': 'warning',
  incomplete: 'queued',
  fits: 'success',
  unmeasured: 'skipped',
});

/** Each freshness state's tone (a UI kit state, as {@link VERDICT_TONE}). */
export const FRESH_TONE = Object.freeze({ stale: 'warning', unmeasured: 'skipped', fresh: 'success' });

/** What each verdict means, for tooltips. */
export const VERDICT_HINT = Object.freeze({
  'does-not-fit': 'a need exceeds the tier',
  'fits-with-tuning': 'fits, but inside the headroom margin',
  incomplete: 'what is measured fits; a need is not measured yet',
  fits: 'both needs fit with headroom',
  unmeasured: 'no figure',
});

/**
 * @param {Verdict | string} v
 * @returns {string}
 */
export function verdictTone(v) {
  return Object.hasOwn(VERDICT_TONE, v) ? VERDICT_TONE[/** @type {Verdict} */ (v)] : 'skipped';
}

/**
 * One row from a view, its tip read (or null) and the settings.
 *
 * @param {RepoView} view
 * @param {TipRead | null} tip
 * @param {{
 *   tiers: readonly Tier[],
 *   headroom: number,
 *   staleAfterMs: number,
 *   staleAfterCommits: number,
 *   regressionPct: number,
 * }} settings
 * @param {number} nowMs
 * @returns {Row}
 */
export function rowOf(view, tip, settings, nowMs) {
  return {
    key: view.key,
    repo: view.repo,
    scope: view.scope,
    ...(view.url ? { url: view.url } : {}),
    ...(view.branch ? { branch: view.branch } : {}),
    figures: view.figures,
    meta: view.meta,
    freshness: classifyFreshness(view, tip, settings, nowMs),
    fits: fitAll(figureValues(view), memoryStatus(view), settings.tiers, settings.headroom),
    regressions: regressions(view, settings.regressionPct),
  };
}

/**
 * Build a panel state; the selected tier defaults to the first target tier,
 * else the first tier, and filters naming nothing known are dropped.
 *
 * @param {Partial<PanelState> & { tiers: readonly Tier[] }} init
 * @returns {PanelState}
 */
export function panelState(init) {
  const tiers = init.tiers;
  const targetTiers = (init.targetTiers ?? []).filter(id => tiers.some(t => t.id === id));
  const tier =
    init.tier && tiers.some(t => t.id === init.tier) ? init.tier : (targetTiers[0] ?? tiers[0]?.id ?? '');
  const sort = init.sort && SORT_KEYS.includes(init.sort.key) ? init.sort : { key: /** @type {SortKey} */ ('verdict'), dir: /** @type {'asc'} */ ('asc') };
  return {
    status: init.status ?? 'ready',
    rows: init.rows ?? [],
    tiers,
    targetTiers,
    tier,
    verdict: init.verdict && VERDICTS.includes(init.verdict) ? init.verdict : null,
    fresh: init.fresh && FRESHNESS.includes(init.fresh) ? init.fresh : null,
    search: (init.search ?? '').slice(0, MAX_SEARCH),
    sort,
    expanded: init.expanded ?? null,
    limit: typeof init.limit === 'number' && init.limit >= PAGE_ROWS ? init.limit : PAGE_ROWS,
    rentHours: clampInput(init.rentHours, RENT_HOURS),
    rentVms: clampInput(init.rentVms, RENT_VMS),
    headroom: typeof init.headroom === 'number' ? init.headroom : DEFAULT_HEADROOM,
    closures: init.closures ?? emptyClosures(),
    devSets: init.devSets ?? {},
    refreshedAt: init.refreshedAt ?? null,
    nextRefreshAt: init.nextRefreshAt ?? null,
    message: init.message ?? null,
    ingest: init.ingest ?? null,
  };
}

/** The selected tier. @param {PanelState} state */
export function selectedTier(state) {
  return state.tiers.find(t => t.id === state.tier) ?? state.tiers[0] ?? null;
}

/**
 * A row's result for a tier (the selected one by default).
 *
 * @param {Row} row
 * @param {string} tierId
 * @returns {FitResult | null}
 */
export function fitOf(row, tierId) {
  return row.fits.find(f => f.tier === tierId) ?? null;
}

/** @param {Row} row @param {PanelState} state */
export function verdictOf(row, state) {
  return fitOf(row, state.tier)?.verdict ?? 'unmeasured';
}

/** The current figures as numbers. @param {Row} row */
function values(row) {
  /** @type {Record<string, number>} */
  const out = {};
  for (const [k, p] of Object.entries(row.figures)) out[k] = p.value;
  return out;
}

/**
 * The bundle's size, unpacked and compressed (the parts known), or nulls.
 *
 * @param {Row} row
 * @returns {{ unpacked: number | null, compressed: number | null }}
 */
export function bundleSize(row) {
  const v = values(row);
  const add = (/** @type {string[]} */ keys) => {
    const known = keys.map(k => v[k]).filter(/** @returns {n is number} */ n => typeof n === 'number');
    return known.length ? known.reduce((a, b) => a + b, 0) : null;
  };
  return {
    unpacked: add(['bundle.nixUnpacked', 'bundle.sourcesUnpacked', 'bundle.nativeStoreUnpacked']),
    compressed: add(['bundle.nixCompressed', 'bundle.sourcesCompressed', 'bundle.nativeStoreCompressed']),
  };
}

/** The disk need (known) or its lower bound. @param {Row} row */
export function diskOf(row) {
  const d = diskNeed(values(row));
  return { known: d.known, bytes: d.need ?? d.lowerBound };
}

/** The memory peaks. @param {Row} row */
export function memoryOf(row) {
  const m = memoryNeed(values(row));
  return {
    build: row.figures['memory.buildPeak']?.value ?? null,
    test: row.figures['memory.testPeak']?.value ?? null,
    peak: m.lowerBound,
  };
}

/**
 * A row's sort key as a tuple, compared element by element: a primary value
 * and, for the verdict and freshness orders, a tie-break (disk need, commits
 * behind) that keeps the most constrained first. Tuples rather than one
 * scaled number, so byte counts never lose precision.
 *
 * @param {Row} row
 * @param {SortKey} key
 * @param {PanelState} state
 * @returns {(number | string)[]}
 */
function sortValue(row, key, state) {
  switch (key) {
    case 'repo':
      return [row.repo.toLowerCase(), row.scope.toLowerCase()];
    case 'bundle':
      return [bundleSize(row).unpacked ?? -1];
    case 'disk':
      return [diskOf(row).bytes ?? -1];
    case 'memory':
      return [memoryOf(row).peak ?? -1];
    case 'freshness':
      return [FRESHNESS.indexOf(row.freshness.state), -(row.freshness.behind ?? 0)];
    case 'verdict':
    default:
      return [VERDICTS.indexOf(verdictOf(row, state)), -(diskOf(row).bytes ?? 0)];
  }
}

/**
 * @param {(number | string)[]} a
 * @param {(number | string)[]} b
 */
function compareTuples(a, b) {
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const x = a[i] ?? -Infinity;
    const y = b[i] ?? -Infinity;
    if (x < y) return -1;
    if (x > y) return 1;
  }
  return 0;
}

/**
 * The rows the filters and the search let through, in the selected order.
 *
 * @param {PanelState} state
 * @returns {Row[]}
 */
export function visibleRows(state) {
  const q = state.search.trim().toLowerCase();
  const rows = state.rows.filter(
    r =>
      (state.verdict === null || verdictOf(r, state) === state.verdict) &&
      (state.fresh === null || r.freshness.state === state.fresh) &&
      (q === '' || r.repo.toLowerCase().includes(q) || r.scope.toLowerCase().includes(q)),
  );
  const { key, dir } = state.sort;
  const sign = dir === 'asc' ? 1 : -1;
  return rows
    .map((r, i) => ({ r, i, v: sortValue(r, key, state) }))
    .sort((a, b) => sign * compareTuples(a.v, b.v) || a.i - b.i)
    .map(x => x.r);
}

/**
 * How many rows each verdict of the selected tier holds, in {@link VERDICTS}
 * order, verdicts with no row left out.
 *
 * @param {PanelState} state
 */
export function verdictCounts(state) {
  /** @type {Map<string, number>} */
  const counts = new Map();
  for (const r of state.rows) counts.set(verdictOf(r, state), (counts.get(verdictOf(r, state)) ?? 0) + 1);
  return VERDICTS.filter(v => counts.has(v)).map(v => ({ key: v, count: counts.get(v) ?? 0 }));
}

/** How many rows each freshness state holds. @param {PanelState} state */
export function freshnessCounts(state) {
  /** @type {Map<string, number>} */
  const counts = new Map();
  for (const r of state.rows) counts.set(r.freshness.state, (counts.get(r.freshness.state) ?? 0) + 1);
  return FRESHNESS.filter(f => counts.has(f)).map(f => ({ key: f, count: counts.get(f) ?? 0 }));
}

/** The rows that need a measurement (stale or unmeasured). @param {PanelState} state */
export function needingMeasurement(state) {
  return state.rows.filter(r => r.freshness.state !== 'fresh');
}

/**
 * The command that measures a repository again (spec § CLI), shown for a stale
 * or unmeasured row.
 *
 * @param {Row} row
 */
export function measureCommand(row) {
  return `ah-cloud-fit measure --checkout <path to ${row.repo}> --build '<build command>' --test '<test command>'`;
}

/**
 * The state after a `contribution/event` from the panel, or null when the
 * event changes nothing.
 *
 * @param {PanelState} state
 * @param {unknown} event
 * @returns {PanelState | null}
 */
export function reduceEvent(state, event) {
  const e = /** @type {{ type?: unknown, name?: unknown, value?: unknown }} */ (event ?? {});
  if (e.type === 'input' && e.name === SEARCH_MODEL) {
    const search = typeof e.value === 'string' ? e.value.slice(0, MAX_SEARCH) : '';
    return search === state.search ? null : { ...state, search };
  }
  if (e.type === 'input' && (e.name === RENT_HOURS_MODEL || e.name === RENT_VMS_MODEL)) {
    // An emptied field is left alone while the viewer types; anything else is
    // rounded and held to the input's bounds.
    if (typeof e.value !== 'string' || e.value.trim() === '' || !Number.isFinite(Number(e.value)))
      return null;
    const field = e.name === RENT_HOURS_MODEL ? 'rentHours' : 'rentVms';
    const v = clampInput(e.value, e.name === RENT_HOURS_MODEL ? RENT_HOURS : RENT_VMS);
    return v === state[field] ? null : { ...state, [field]: v };
  }
  if (e.type !== 'action' || typeof e.name !== 'string') return null;
  const at = e.name.indexOf(':');
  if (at < 0) return null;
  const kind = e.name.slice(0, at);
  const arg = e.name.slice(at + 1);
  switch (kind) {
    case ACTIONS.tier:
      return state.tiers.some(t => t.id === arg) ? { ...state, tier: arg } : null;
    case ACTIONS.verdict:
      if (arg === 'all') return { ...state, verdict: null };
      return VERDICTS.includes(arg) ? { ...state, verdict: /** @type {Verdict} */ (arg) } : null;
    case ACTIONS.fresh:
      if (arg === 'all') return { ...state, fresh: null };
      return FRESHNESS.includes(arg) ? { ...state, fresh: /** @type {FreshnessState} */ (arg) } : null;
    case ACTIONS.sort: {
      if (!SORT_KEYS.includes(arg)) return null;
      const key = /** @type {SortKey} */ (arg);
      // A second click reverses; a new size column starts largest first.
      const dir =
        state.sort.key === key
          ? state.sort.dir === 'asc'
            ? 'desc'
            : 'asc'
          : key === 'repo' || key === 'verdict' || key === 'freshness'
            ? 'asc'
            : 'desc';
      return { ...state, sort: { key, dir } };
    }
    case ACTIONS.more:
      return { ...state, limit: state.limit + PAGE_ROWS };
    case ACTIONS.devset: {
      const sep = arg.indexOf(DEVSET_SEP);
      if (sep < 0) return null;
      const rowKey = arg.slice(0, sep);
      const sib = arg.slice(sep + 1);
      if (!candidates(state.closures, rowKey).some(c => c.available && c.key === sib)) return null;
      const now = state.devSets[rowKey] ?? [];
      const next = now.includes(sib) ? now.filter(k => k !== sib) : [...now, sib].sort();
      return { ...state, devSets: { ...state.devSets, [rowKey]: next } };
    }
    case ACTIONS.expand:
      return state.rows.some(r => r.key === arg)
        ? { ...state, expanded: state.expanded === arg ? null : arg }
        : null;
    default:
      return null;
  }
}

/**
 * A row's develop set: the overlap with the viewer's checked siblings, and
 * the selected tier's verdict for the repository with them (spec § Develop
 * set and dependency overlap), or null when the repository has no closure.
 *
 * @param {PanelState} state
 * @param {Row} row
 * @returns {{ overlap: import('./overlap.mjs').Overlap, fit: FitResult | null } | null}
 */
export function developSetOf(state, row) {
  const overlap = overlapFor(state.closures, row.key, state.devSets[row.key] ?? []);
  if (!overlap) return null;
  const tier = selectedTier(state);
  const fit = tier
    ? fitFor(
        figuresWithDevelopSet(values(row), overlap),
        // memoryStatus reads only the figures and the metadata a row carries.
        memoryStatus(/** @type {RepoView} */ (/** @type {unknown} */ (row))),
        tier,
        state.headroom,
      )
    : null;
  return { overlap, fit };
}

/**
 * An ISO time as `YYYY-MM-DD HH:MM UTC`, or null.
 *
 * @param {string | number | null} t
 */
export function formatUtc(t) {
  if (t === null) return null;
  const d = new Date(t);
  if (Number.isNaN(d.getTime())) return null;
  return `${d.toISOString().slice(0, 16).replace('T', ' ')} UTC`;
}

/**
 * The short form of a commit id (12 hex digits).
 *
 * @param {string} commit
 */
export function shortCommit(commit) {
  return commit.slice(0, 12);
}

/** A figure's human name. */
export const FIGURE_LABEL = Object.freeze({
  'bundle.nixUnpacked': 'Nix half, unpacked',
  'bundle.nixCompressed': 'Nix half, compressed',
  'bundle.sourcesUnpacked': 'sources, unpacked',
  'bundle.sourcesCompressed': 'sources, compressed',
  'bundle.nativeStoreUnpacked': 'native store, unpacked',
  'bundle.nativeStoreCompressed': 'native store, compressed',
  'bundle.restorePeak': 'restore peak',
  'disk.clean': 'clean build and tests',
  'disk.incremental': 'edit headroom',
  'disk.steady': 'steady disk need',
  'memory.buildPeak': 'build memory peak',
  'memory.testPeak': 'test memory peak',
});

/** @param {string} figure */
export function figureLabel(figure) {
  return Object.hasOwn(FIGURE_LABEL, figure) ? FIGURE_LABEL[/** @type {keyof typeof FIGURE_LABEL} */ (figure)] : figure;
}

/** An https URL as given, else null (only these become links). @param {unknown} url */
export function httpsUrl(url) {
  if (typeof url !== 'string') return null;
  try {
    return new URL(url).protocol === 'https:' ? url : null;
  } catch {
    return null;
  }
}

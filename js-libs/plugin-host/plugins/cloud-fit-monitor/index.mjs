// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * cloud-fit-monitor: every repository's last measured bundle size, build and
 * test memory and disk need, whether it fits each cloud agent's VM, and
 * whether the measurement is still current
 * (specs/Workspace-Cloud-Fit-Monitor.md; milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org).
 *
 * Each refresh:
 *
 * 1. ingests the spool (`spool.mjs`): the files the extension's CLI and the
 *    passive producers dropped into the plugin's private storage directory
 *    (`ctx.storage`, PF-AREQ7) are validated (`records.mjs`) and appended to
 *    the plugin's own series (`ctx.timeseries`, PF-AREQ6);
 * 2. reads every figure's newest points per repository back from the series
 *    and builds a view per repository (`store.mjs`), adding the repositories
 *    the `repos` option lists and nothing measured;
 * 3. reads each repository's branch tip through `repositories.read` and how
 *    many commits each measured commit is behind it (`freshness.mjs`);
 *    A closures document in the spool (`overlap.mjs`) is merged into the
 *    develop-set closures the panel's expanded rows read;
 * 4. computes the verdict per tier (`fit.mjs`) and the rows
 *    (`panel-state.mjs`), pushes the web and TUI frames (`render-web.mjs`,
 *    `render-tui.mjs`) and syncs the inbox items (`inbox-items.mjs`).
 *
 * A file arriving in the spool is picked up within a second through a
 * directory watch; the `refresh-interval` poll is the fallback and also
 * re-reads the tips. The viewer's choices (tier, filters, search, sort,
 * expanded row) live in the worker and survive every refresh and option
 * change. The plugin holds no credential and no network grant.
 *
 * Plain ESM JavaScript so it loads directly in a worker with no build step.
 */

import { mkdirSync, watch } from 'node:fs';
import { join } from 'node:path';
import { FIGURES } from './records.mjs';
import { FULL_COMMIT_RE, contributingCommits } from './freshness.mjs';
import { HISTORY, META_SERIES, buildViews, seriesOf, unmeasuredView } from './store.mjs';
import { panelState, reduceEvent, rowOf } from './panel-state.mjs';
import { PANEL_ID, renderWeb } from './render-web.mjs';
import { renderTui } from './render-tui.mjs';
import { INBOX_CONTRIBUTION_ID, inboxChanges, inboxItems } from './inbox-items.mjs';
import { Poller, monitorSettings, urlKey } from './settings.mjs';
import { INCOMING, ingestSpool, readClosures } from './spool.mjs';
import { emptyClosures } from './overlap.mjs';

/** The panel's declared `minSize` (as in `ah-plugin.json`). */
export const PANEL_MIN_SIZE = Object.freeze({ w: 40, h: 3 });

/** The TUI box until the host reports one: the `minSize`. */
const MIN_SIZE_TUI_BOX = Object.freeze({ cols: PANEL_MIN_SIZE.w, rows: PANEL_MIN_SIZE.h });

/** How many repositories' tips are read at once. */
const TIP_CONCURRENCY = 6;

/** How long the spool watch waits for a burst of files to settle. */
const WATCH_DEBOUNCE_MS = 300;

/** @typedef {import('./store.mjs').StoredPoint} StoredPoint */
/** @typedef {import('./freshness.mjs').TipRead} TipRead */

/**
 * The TUI box a `resize` event reports, or null.
 *
 * @param {unknown} event
 */
export function boxOfResize(event) {
  const e = /** @type {{ type?: unknown, value?: { w?: unknown, h?: unknown } }} */ (event ?? {});
  if (e.type !== 'resize' || !e.value || typeof e.value !== 'object') return null;
  const { w, h } = e.value;
  const side = (/** @type {unknown} */ n) => typeof n === 'number' && Number.isInteger(n) && n > 0;
  return side(w) && side(h) ? { cols: /** @type {number} */ (w), rows: /** @type {number} */ (h) } : null;
}

/**
 * Read a repository's tip and how far behind it each commit is, or null when
 * the tip cannot be read (no grant, no fetcher, not fetched, a refusal).
 *
 * @param {any} repositories `ctx.repositories`
 * @param {string} url
 * @param {string | undefined} branch the measured branch, else the default
 * @param {string[]} commits full commit ids
 * @returns {Promise<TipRead | null>}
 */
export async function readTip(repositories, url, branch, commits) {
  if (!repositories || commits.length === 0) return null;
  try {
    let base = branch;
    if (!base) {
      const state = await repositories.query(url);
      const remote = (state?.remotes ?? []).find((/** @type {any} */ r) => typeof r.defaultBranch === 'string');
      base = remote?.defaultBranch;
      if (!base) return null;
    }
    const cmp = await repositories.compare(url, base, { heads: commits });
    const remote = (cmp?.remotes ?? [])[0];
    if (!cmp?.fetched || !remote) return null;
    /** @type {Map<string, number | null>} */
    const behind = new Map();
    for (const h of remote.heads ?? []) {
      behind.set(String(h.head), h.known && typeof h.behind === 'number' ? h.behind : null);
    }
    return { branch: base, behind };
  } catch {
    return null;
  }
}

/**
 * Run `fn` over `items`, at most `limit` at a time, in order of the results.
 *
 * @template T, R
 * @param {T[]} items
 * @param {number} limit
 * @param {(item: T) => Promise<R>} fn
 * @returns {Promise<R[]>}
 */
async function mapLimited(items, limit, fn) {
  /** @type {R[]} */
  const out = new Array(items.length);
  let next = 0;
  const lane = async () => {
    while (next < items.length) {
      const i = next++;
      out[i] = await fn(/** @type {T} */ (items[i]));
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, lane));
  return out;
}

/**
 * @typedef {object} ActivateDeps test seams; the plugin host passes none
 * @property {() => number} [now]
 * @property {(fn: () => void, ms: number) => unknown} [setTimer]
 * @property {(handle: unknown) => void} [clearTimer]
 * @property {boolean} [watchSpool] default true
 */

/**
 * Activate the monitor.
 *
 * @param {any} ctx the plugin context
 * @param {ActivateDeps} [deps]
 */
export async function activate(ctx, deps = {}) {
  const contributionId = ctx.registerPanel({
    id: PANEL_ID,
    title: 'Cloud fit',
    minSize: { w: PANEL_MIN_SIZE.w, h: PANEL_MIN_SIZE.h },
    span: 'row',
  });
  const now = deps.now ?? (() => Date.now());
  let settings = monitorSettings(ctx.options);
  let state = panelState({ tiers: settings.tiers, targetTiers: settings.targetTiers, status: 'loading' });
  /** @type {{ cols: number, rows: number }} */
  let tuiBox = MIN_SIZE_TUI_BOX;
  const show = (/** @type {typeof state} */ next) => {
    state = next;
    ctx.pushWebFrame(contributionId, renderWeb(state), 'outer');
    ctx.pushTuiFrame(contributionId, renderTui(state, tuiBox));
  };

  /** @type {Map<string, string>} */
  let heldInbox = new Map();
  const syncInbox = () => {
    const { upserts, retracts, held } = inboxChanges(heldInbox, inboxItems(state));
    heldInbox = held;
    for (const item of upserts) ctx.upsertInbox?.(INBOX_CONTRIBUTION_ID, item);
    for (const id of retracts) ctx.retractInbox?.(INBOX_CONTRIBUTION_ID, id);
  };

  ctx.onEvent((/** @type {unknown} */ event) => {
    const box = boxOfResize(event);
    if (box) {
      tuiBox = box;
      ctx.pushTuiFrame(contributionId, renderTui(state, tuiBox));
      return;
    }
    const next = reduceEvent(state, event);
    if (next) show(next);
  });

  /** The storage directory, once known (null: unavailable, the reason in `storageProblem`). */
  /** @type {string | null} */
  let storageDir = null;
  let storageProblem = '';
  try {
    storageDir = await ctx.storage.dir();
  } catch (err) {
    storageProblem = err instanceof Error ? err.message : String(err);
  }

  /** @type {import('./panel-state.mjs').IngestNote | null} */
  let lastIngest = null;
  /** The develop-set closures; read from storage at the first refresh and after each ingest that adds some. */
  let closures = emptyClosures();
  let closuresRead = false;
  /** The repository URLs whose interest was registered (renewed when the option changes). */
  let registered = '';

  const refresh = async () => {
    const t = now();
    /** @type {string[]} */
    const notes = [];
    // 1. The spool.
    if (storageDir !== null) {
      try {
        const ingested = await ingestSpool(
          storageDir,
          (series, points) => ctx.timeseries.append(series, points),
          t,
        );
        if (ingested.files > 0) {
          lastIngest = {
            files: ingested.files,
            records: ingested.records,
            rejected: ingested.rejected,
            at: new Date(t).toISOString(),
          };
        }
        if (ingested.problems.length) notes.push(`Some spool files could not be read: ${ingested.problems.join('; ')}`);
        if (!closuresRead || ingested.closures > 0) {
          closures = await readClosures(storageDir);
          closuresRead = true;
        }
      } catch (err) {
        notes.push(`Reading the spool failed: ${err instanceof Error ? err.message : String(err)}`);
      }
    } else {
      notes.push(`No spool: the plugin storage directory is unavailable (${storageProblem}).`);
    }
    // 2. The series.
    /** @type {Map<string, StoredPoint[]>} */
    const bySeries = new Map();
    try {
      for (const series of [...FIGURES.map(seriesOf), META_SERIES]) {
        const answer = await ctx.timeseries.query(series, {
          latestBy: ['repo', 'scope'],
          perGroup: series === META_SERIES ? 1 : HISTORY,
        });
        bySeries.set(series, answer.points);
      }
    } catch (err) {
      const why = err instanceof Error ? err.message : String(err);
      show({
        ...state,
        status: 'error',
        message: `Reading the measurements failed: ${why}${state.rows.length ? '. Showing the last refresh.' : ''}`,
        nextRefreshAt: new Date(now() + settings.refreshMs).toISOString(),
      });
      return;
    }
    const views = [...buildViews(bySeries).values()];
    const measuredUrls = new Set(views.filter(v => v.url).map(v => urlKey(/** @type {string} */ (v.url))));
    for (const r of settings.repos) {
      if (!measuredUrls.has(urlKey(r.url))) views.push(unmeasuredView(r.name, r.url));
    }
    // 3. The tips (and the fetcher's interest in the repositories the options name).
    const repoUrls = settings.repos.map(r => r.url).join('\n');
    if (repoUrls !== registered && typeof ctx.repositories?.registerInterest === 'function') {
      registered = repoUrls;
      for (const r of settings.repos) void ctx.repositories.registerInterest(r.url).catch(() => {});
    }
    const tips = await mapLimited(views, TIP_CONCURRENCY, v => {
      const commits = contributingCommits(v).filter(c => FULL_COMMIT_RE.test(c));
      return v.url && commits.length ? readTip(ctx.repositories, v.url, v.branch, commits) : Promise.resolve(null);
    });
    // 4. Rows, frames, inbox.
    const rows = views.map((v, i) => rowOf(v, tips[i] ?? null, settings, t));
    show(
      panelState({
        ...state,
        status: 'ready',
        rows,
        tiers: settings.tiers,
        targetTiers: settings.targetTiers,
        headroom: settings.headroom,
        closures,
        refreshedAt: new Date(t).toISOString(),
        nextRefreshAt: new Date(t + settings.refreshMs).toISOString(),
        message: notes.length ? notes.join(' ') : null,
        ingest: lastIngest,
      }),
    );
    syncInbox();
  };

  const poller = new Poller({
    run: refresh,
    ...(deps.setTimer ? { setTimer: deps.setTimer } : {}),
    ...(deps.clearTimer ? { clearTimer: deps.clearTimer } : {}),
  });

  if (typeof ctx.onOptionsChanged === 'function') {
    ctx.onOptionsChanged((/** @type {Readonly<Record<string, unknown>>} */ options) => {
      settings = monitorSettings(options);
      poller.setInterval(settings.refreshMs);
      poller.refreshNow();
    });
  }

  // A file arriving in the spool refreshes at once (debounced); the poll is the fallback.
  if (storageDir !== null && deps.watchSpool !== false) {
    try {
      /** @type {ReturnType<typeof setTimeout> | undefined} */
      let pending;
      mkdirSync(join(storageDir, INCOMING), { recursive: true, mode: 0o700 });
      const watcher = watch(join(storageDir, INCOMING), () => {
        if (pending !== undefined) clearTimeout(pending);
        pending = setTimeout(() => {
          pending = undefined;
          poller.refreshNow();
        }, WATCH_DEBOUNCE_MS);
      });
      watcher.on('error', () => {});
      watcher.unref?.();
    } catch {
      // No watch on this file system: the poll still reads the spool.
    }
  }

  show(state);
  await poller.start(settings.refreshMs);
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * promotion-monitor — where each repository's `agents` -> `dev` promotion
 * stands (milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * The phase model (`phases.mjs`) runs over the facts the repository state
 * reader (`repo-state-reader.mjs`, PMON-M6) returns: Git-visible facts from
 * the Repository State Fetcher, pull requests from the forge reader
 * (`forge-reader.mjs`); the rows become a panel state
 * (`panel-state.mjs`) that the pure renderers turn into the web frame
 * (`render-web.mjs`) and the TUI frame (`render-tui.mjs`). PMON-P1 shows those
 * renderers as StoryBook prototypes. Its settings are plugin options the host
 * passes (`settings.mjs`); it polls at the `refresh-interval` option and applies
 * a changed option without a restart (PMON-M2), and both frames show the last
 * refresh and the next read. The TUI frame is laid out for the box the host
 * reports (PF-AREQ3): the wide layout from 60 columns, the counts per phase
 * below.
 *
 * Inbox items (PMON-M3, `inbox-items.mjs`): after every read the plugin raises
 * an item for each repository that needs someone (several unlanded branches,
 * Step 5 owed, a pull request closed unmerged, a red pull request with no push
 * for the `pr-red-quiet` option) and retracts the item of a condition that
 * cleared, by its stable id; a changed `pr-red-quiet` re-evaluates the last
 * read at once.
 *
 * Owning sessions (PMON-M3): every refresh also reads the tenant's running
 * sessions through the `sessions.read` capability (`ctx.sessions.list`,
 * protocol 1.3; the manifest declares `"sessions": ["read"]`, the operator's
 * decision of 2026-11-22), at the same time as GitHub, and joins them to the
 * rows through the `campaigns` option (`sessions.mjs`). With sessions known,
 * a stale stabilisation branch that no session owns and an owning session
 * that awaits input raise their items too. A failed sessions read leaves
 * owners unknown, not absent: the rows stay, the Session column shows "—",
 * nothing new is raised from owners, and the owner-dependent items already
 * held are kept (`heldWhileSessionsUnknown`), since their conditions were not
 * seen to clear. A host with no session source (code `unavailable`, an older
 * host or core) is shown as owners not read, with no error.
 *
 * Forge access (PMON-M4, the operator's decision (2) of 2026-11-22): the
 * monitor consumes `forge.provider@1.1` through the host broker and holds no
 * token; on a server with a GitHub token configured the host offers the
 * server's own provider, `core:github`, which makes the GitHub calls. For the
 * live tests the host's environment may select a recorded `core:github` and
 * the capture's clock (`AH_PLUGIN_HTTP_FIXTURES`, `fixture-reader.mjs`).
 *
 * Repository state (PMON-M6, the operator's decisions of 2026-11-26): the
 * branches, tips and comparisons come from the server's Repository State
 * Fetcher through the `repositories.read` capability (the manifest declares
 * `"repositories": ["read"]`), and the forge is polled at `refresh-interval`
 * for pull requests and their checks only. The monitor registers the
 * fetcher's interest in the repositories its options name by URL, and a
 * `repositories/changed` notice that moves one of a repository's `dev`,
 * `agents` or `agents-to-dev-*` branches re-reads that repository alone at
 * once. Where the fetcher cannot answer (none on this server, the grant
 * missing, or a repository it has not fetched), the forge is read for the
 * whole fact set as in PMON-M4 (see `repo-state-reader.mjs`).
 *
 * Like every plugin it runs only when the server enables `experimental.plugins`
 * and the plugin is installed with its capabilities granted.
 *
 * Plain ESM JavaScript so it loads directly in a worker with no build step.
 */

import { byUrgency, classify } from './phases.mjs';
import { createRepoStateReader, canonicalOf, noticeTouchesPromotion } from './repo-state-reader.mjs';
import { panelState, reduceEvent, withSessions } from './panel-state.mjs';
import { PANEL_ID, renderWeb } from './render-web.mjs';
import { renderTui } from './render-tui.mjs';
import { Poller, monitorSettings, sameRepos, urlNamedRepos } from './settings.mjs';
import { recordedClockMs } from './fixture-reader.mjs';
import {
  INBOX_CONTRIBUTION_ID,
  heldWhileSessionsUnknown,
  inboxChanges,
  inboxItems,
} from './inbox-items.mjs';
import { joinSessions } from './sessions.mjs';

/**
 * Read and classify every repository.
 *
 * @param {{ fetchRepos(repos: string[]): Promise<Map<string, { facts: any, errors: string[] }>> }} reader
 * @param {string[]} repos repository specs (`name` or `owner/name`)
 * @param {number} nowMs
 */
export async function collectRows(reader, repos, nowMs) {
  const fetched = await reader.fetchRepos(repos);
  const rows = [];
  for (const [repo, { facts, errors }] of fetched) {
    rows.push({ ...classify(repo, facts, nowMs), errors });
  }
  return byUrgency(rows);
}

/**
 * The panel's declared `minSize` (as in `ah-plugin.json`), in cells.
 */
export const PANEL_MIN_SIZE = Object.freeze({ w: 40, h: 3 });

/**
 * The box the TUI frame is laid out for until the host reports one: the
 * panel's `minSize` (`specs/Plugin-Framework.md` § Box size, "A plugin that has
 * received no box renders for its `minSize`").
 *
 * @type {import('./render-tui.mjs').TuiBox}
 */
export const MIN_SIZE_TUI_BOX = Object.freeze({ cols: PANEL_MIN_SIZE.w, rows: PANEL_MIN_SIZE.h });

/**
 * Push the panel's web and TUI frames for a state, the TUI frame laid out for
 * `box`: the box the host last reported (PF-AREQ3), else the panel's `minSize`
 * ({@link MIN_SIZE_TUI_BOX}).
 *
 * @param {any} ctx the plugin context
 * @param {string} contributionId
 * @param {import('./panel-state.mjs').PanelState} state
 * @param {import('./render-tui.mjs').TuiBox} [box]
 */
export function render(ctx, contributionId, state, box = MIN_SIZE_TUI_BOX) {
  ctx.pushWebFrame(contributionId, renderWeb(state), 'outer');
  ctx.pushTuiFrame(contributionId, renderTui(state, box));
}

/**
 * The TUI box a `resize` contribution event reports (`value: { w, h }`, the
 * host's `contribution/resize`; `specs/Plugin-Framework.md` § Box size), or
 * `null` when the event is not one or its size is not a positive whole number
 * of columns and rows.
 *
 * @param {unknown} event
 * @returns {import('./render-tui.mjs').TuiBox | null}
 */
export function boxOfResize(event) {
  const e = /** @type {{ type?: unknown, value?: { w?: unknown, h?: unknown } }} */ (event ?? {});
  if (e.type !== 'resize' || !e.value || typeof e.value !== 'object') return null;
  const { w, h } = e.value;
  const side = (/** @type {unknown} */ n) => typeof n === 'number' && Number.isInteger(n) && n > 0;
  return side(w) && side(h) ? { cols: /** @type {number} */ (w), rows: /** @type {number} */ (h) } : null;
}

/**
 * @typedef {object} ActivateDeps test seams; the plugin host passes none
 * @property {MonitorReader} [reader]
 *   the reader (default: `createRepoStateReader` over the context's
 *   `repositories.read` and broker)
 * @property {(fn: () => void, ms: number) => unknown} [setTimer]
 * @property {(handle: unknown) => void} [clearTimer]
 * @property {() => number} [now]
 * @property {Record<string, string | undefined>} [env] the host's environment
 *   (default `process.env`), read for `AH_PLUGIN_HTTP_FIXTURES` only: the
 *   capture clock of the live tests (see `fixture-reader.mjs`)
 */

/**
 * @typedef {object} MonitorReader
 * @property {(repos: string[]) => Promise<Map<string, { facts: any, errors: string[] }>>} fetchRepos
 * @property {(urls: string[]) => Promise<unknown>} [registerInterest]
 */

/**
 * The read of the tenant's running sessions the context offers: the
 * `sessions.read` capability's `ctx.sessions.list` (protocol 1.3), or `null`
 * on a host that predates it (owners then stay unknown).
 *
 * @param {any} ctx
 * @returns {(() => Promise<readonly import('./sessions.mjs').PlainSession[]>) | null}
 */
export function sessionsReader(ctx) {
  const api = ctx?.sessions;
  if (!api || typeof api.list !== 'function') return null;
  return () => api.list({ status: 'running' });
}

/**
 * The code of a failed sessions read (`unavailable` when the host or core has
 * no session source, `not-granted`, `failed`, ...), or `failed` when the error
 * names none.
 *
 * @param {unknown} err
 */
function sessionsErrorCode(err) {
  const code = /** @type {{ code?: unknown }} */ (err ?? {}).code;
  return typeof code === 'string' && code.length > 0 ? code : 'failed';
}

/**
 * Activate the monitor. Its settings come from `ctx.options` (the repositories,
 * the refresh interval, the campaign map, the pr-red quiet time; see
 * `settings.mjs`), and a changed option reaches it through
 * `ctx.onOptionsChanged`: a new interval reschedules the next poll, a new
 * repository list refreshes at once, and the worker keeps its state (the
 * filter, the rows) throughout. With no repository configured it shows "No
 * repositories configured." and makes no network call.
 *
 * @param {any} ctx the plugin context
 * @param {ActivateDeps} [deps]
 */
export async function activate(ctx, deps = {}) {
  const contributionId = ctx.registerPanel({
    id: PANEL_ID,
    title: 'Promotions',
    minSize: { w: PANEL_MIN_SIZE.w, h: PANEL_MIN_SIZE.h },
  });
  // A capture clock the host's environment selects (the live tests, whose
  // host offers a recorded provider; never set in production) replaces the
  // wall clock, so the phases are the ones the capture had.
  const recordedClock = deps.now ? null : recordedClockMs(deps.env ?? process.env);
  const now = deps.now ?? (recordedClock !== null ? () => recordedClock : () => Date.now());

  // Owning sessions are known only once a read of them succeeded; until then,
  // and after a failed read, they are unknown and the Session column shows "—".
  let sessionsKnown = false;
  const readSessions = sessionsReader(ctx);
  let state = panelState({ sessionsKnown });
  // The TUI box the host last reported; until then the panel's minSize.
  let tuiBox = MIN_SIZE_TUI_BOX;
  const show = (/** @type {typeof state} */ next) => {
    state = next;
    render(ctx, contributionId, state, tuiBox);
  };

  ctx.onEvent((/** @type {unknown} */ event) => {
    // A new box: only the TUI frame depends on it (the web panel lays itself
    // out with CSS), so only that frame is pushed again, for the new box. Below
    // `WIDE_MIN_COLS` columns `renderTui` draws the counts per phase only.
    const box = boxOfResize(event);
    if (box) {
      tuiBox = box;
      ctx.pushTuiFrame(contributionId, renderTui(state, tuiBox));
      return;
    }
    const next = reduceEvent(state, event);
    if (next) show(next);
  });

  // An older host passes no options (protocol 1.1 and before): the monitor
  // then has no repositories and shows its unconfigured state.
  let settings = monitorSettings(ctx.options);

  // The inbox items this worker has upserted (id -> item JSON), and the last
  // ready state they were raised from (re-evaluated when `pr-red-quiet`
  // changes). A failed read keeps the items: their conditions were not seen to
  // clear.
  /** @type {Map<string, string>} */
  let heldInbox = new Map();
  /** @type {typeof state | null} */
  let inboxState = null;
  const syncInbox = (/** @type {typeof state | null} */ from) => {
    inboxState = from;
    const items = from ? inboxItems(from, { redQuietHours: settings.redQuietHours }) : [];
    // Owners unknown is not "no owner": an owner-dependent item already held
    // stays until a read shows its condition cleared.
    const keep = from ? heldWhileSessionsUnknown(from, heldInbox) : new Map();
    const { upserts, retracts, held } = inboxChanges(heldInbox, items, keep);
    heldInbox = held;
    for (const item of upserts) ctx.upsertInbox?.(INBOX_CONTRIBUTION_ID, item);
    for (const id of retracts) ctx.retractInbox?.(INBOX_CONTRIBUTION_ID, id);
  };

  /**
   * Start reading the tenant's running sessions, alongside the GitHub read.
   * Settles to the sessions, or to the failure (never rejects).
   *
   * @returns {Promise<{ sessions: readonly import('./sessions.mjs').PlainSession[] } | { error: unknown } | null>}
   */
  const startSessionsRead = () =>
    readSessions
      ? Promise.resolve()
          .then(readSessions)
          .then(
            sessions => ({ sessions: Array.isArray(sessions) ? sessions : [] }),
            error => ({ error }),
          )
      : Promise.resolve(null);

  /**
   * The rows with their owning sessions from a settled sessions read; sets
   * `sessionsKnown` and returns a note for a failed read.
   *
   * @param {Awaited<ReturnType<typeof collectRows>>} rows
   * @param {Awaited<ReturnType<typeof startSessionsRead>>} read
   * @returns {{ rows: typeof rows, note: string | null }}
   */
  const attachSessions = (rows, read) => {
    if (read === null) {
      // A host that predates `sessions.read`: owners are not read.
      sessionsKnown = false;
      return { rows, note: null };
    }
    if ('sessions' in read) {
      sessionsKnown = true;
      lastOwners = joinSessions(settings.campaigns, read.sessions, now());
      return { rows: withSessions(rows, lastOwners), note: null };
    }
    // Unknown, not absent: the rows show "—", no owner-dependent item is
    // raised, and those already held are kept.
    sessionsKnown = false;
    // No session source (an older host or core, or none on this server): owners
    // are simply not read, as on a host that predates the capability.
    if (sessionsErrorCode(read.error) === 'unavailable') return { rows, note: null };
    const why = read.error instanceof Error ? read.error.message : String(read.error);
    return { rows, note: `Reading sessions failed: ${why}. Sessions show as unknown.` };
  };
  /** @type {MonitorReader | undefined} */
  let reader = deps.reader;

  // One read at a time, a full refresh or a repository's re-read, in the
  // order asked: a re-read for a change notice never overtakes a refresh that
  // started before it, nor is overwritten by one.
  /** @type {Promise<unknown>} */
  let tail = Promise.resolve();
  const exclusive = (/** @type {() => Promise<void>} */ fn) => {
    const run = tail.then(fn, fn);
    tail = run.catch(() => {});
    return run;
  };

  /** The sessions joined to the rows by the last read that knew them. */
  /** @type {Map<string, any> | null} */
  let lastOwners = null;

  /** Create the reader once; false (and the error shown) when there is none. */
  const ensureReader = () => {
    // No token, no network: the forge is read through the host broker
    // (`forge.provider@1.1`), whose provider holds the credential, and the
    // repositories' Git state through `repositories.read`.
    if (!reader) {
      try {
        reader = createRepoStateReader(ctx);
      } catch (err) {
        poller.stop();
        const why = err instanceof Error ? err.message : String(err);
        show(panelState({ status: 'forge-error', message: `Reading GitHub failed: ${why}`, sessionsKnown }));
        return false;
      }
    }
    return true;
  };

  const refresh = async () => {
    const repos = settings.repos;
    if (!ensureReader()) return;
    const current = /** @type {MonitorReader} */ (reader);
    // The fetcher's interest in the repositories the options name by URL
    // (renewed by the core while the options name them); a refusal or a
    // server without a fetcher changes nothing here.
    void current.registerInterest?.(urlNamedRepos(ctx.options)).catch(() => {});
    // Only the first read shows the loading state; a refresh keeps the rows.
    if (state.rows.length === 0) {
      show(panelState({ status: 'loading', filter: state.filter, sessionsKnown }));
    }
    // Sessions are read at the same time as GitHub, so a slow answer costs no
    // extra wait; a GitHub failure discards it with the rows.
    const sessionsRead = startSessionsRead();
    try {
      const { rows, note } = attachSessions(await collectRows(current, repos, now()), await sessionsRead);
      show(
        panelState({
          rows,
          refreshedAt: new Date(now()).toISOString(),
          // The poller arms the next read at its interval once this run ends.
          nextRefreshAt: new Date(now() + poller.intervalMs).toISOString(),
          filter: state.filter,
          message: note,
          sessionsKnown,
        }),
      );
      syncInbox(state);
    } catch (err) {
      // A failed refresh keeps the rows of the last one that worked and its
      // time, so the panel still says how fresh what it shows is.
      const why = err instanceof Error ? err.message : String(err);
      show(
        panelState({
          status: 'forge-error',
          message:
            state.rows.length > 0
              ? `Reading GitHub failed: ${why}. Showing the last refresh.`
              : `Reading GitHub failed: ${why}`,
          rows: state.rows,
          refreshedAt: state.refreshedAt,
          nextRefreshAt: new Date(now() + poller.intervalMs).toISOString(),
          filter: state.filter,
          sessionsKnown,
        }),
      );
    }
  };

  /**
   * Re-read some repositories only (a change notice moved one of their
   * promotion branches) and put their rows in place of the old ones, keeping
   * every other row, the owners already joined and the refresh times. Before
   * the first read has rows there is nothing to update: the read in flight or
   * the next one shows them.
   *
   * @param {string[]} specs
   */
  const rereadRepos = async specs => {
    if (state.rows.length === 0 || specs.length === 0 || !ensureReader()) return;
    try {
      const fresh = await collectRows(/** @type {MonitorReader} */ (reader), specs, now());
      const owned = sessionsKnown && lastOwners ? withSessions(fresh, lastOwners) : fresh;
      const byRepo = new Map(owned.map(r => [r.repo, r]));
      const rows = state.rows.map(r => {
        const next = byRepo.get(r.repo);
        if (!next) return r;
        byRepo.delete(r.repo);
        return 'session' in r && !('session' in next) ? { ...next, session: r.session } : next;
      });
      show(panelState({ ...state, rows: [...rows, ...byRepo.values()], message: state.message }));
      syncInbox(state);
    } catch (err) {
      const why = err instanceof Error ? err.message : String(err);
      show({ ...state, message: `Re-reading ${specs.join(', ')} failed: ${why}.` });
    }
  };

  // Change notices (protocol 1.8): a hint to re-read, never the state itself.
  // Notices are not durable, so every poll re-reads the fetcher's model too.
  /** @type {Set<string>} */
  const changed = new Set();
  if (typeof ctx.repositories?.onChanged === 'function') {
    ctx.repositories.onChanged((/** @type {any} */ notice) => {
      if (!noticeTouchesPromotion(notice)) return;
      const specs = settings.repos.filter(spec => {
        try {
          return canonicalOf(spec) === notice.canonical;
        } catch {
          return false;
        }
      });
      if (specs.length === 0) return;
      for (const spec of specs) changed.add(spec);
      void exclusive(async () => {
        const batch = [...changed];
        changed.clear();
        await rereadRepos(batch);
      });
    });
  }

  const poller = new Poller({
    run: () => exclusive(refresh),
    ...(deps.setTimer ? { setTimer: deps.setTimer } : {}),
    ...(deps.clearTimer ? { clearTimer: deps.clearTimer } : {}),
    // A poll armed for another time than the frame shows (the interval
    // changed): show the new next read. A run's own arming matches the time
    // its frame already shows, so it pushes nothing more.
    onSchedule: (/** @type {number} */ ms) => {
      const next = now() + ms;
      const shown = state.nextRefreshAt === null ? NaN : Date.parse(state.nextRefreshAt);
      if (state.status === 'loading' || Math.abs(next - shown) < 1000) return;
      show({ ...state, nextRefreshAt: new Date(next).toISOString() });
    },
  });

  const unconfigured = () => {
    poller.stop();
    show(panelState({ message: 'No repositories configured.', filter: state.filter, sessionsKnown }));
    // Nothing is watched, so nothing needs someone.
    syncInbox(null);
  };

  if (typeof ctx.onOptionsChanged === 'function') {
    ctx.onOptionsChanged((/** @type {Readonly<Record<string, unknown>>} */ options) => {
      const previous = settings;
      settings = monitorSettings(options);
      if (settings.repos.length === 0) {
        unconfigured();
      } else if (!poller.active) {
        void poller.start(settings.refreshMs);
      } else if (
        !sameRepos(previous, settings) ||
        (readSessions && JSON.stringify(previous.campaigns) !== JSON.stringify(settings.campaigns))
      ) {
        // New repositories, or (with a sessions source) a new campaign map
        // whose owners only a read can join: read at once.
        poller.setInterval(settings.refreshMs);
        poller.refreshNow();
      } else {
        poller.setInterval(settings.refreshMs);
        // A new quiet time decides pr-red over the rows already read; the
        // next read uses it too.
        if (previous.redQuietHours !== settings.redQuietHours && inboxState) syncInbox(inboxState);
      }
    });
  }

  if (settings.repos.length === 0) {
    unconfigured();
    return;
  }
  // The first read completes before activation ends, as before; polling then
  // continues on the configured interval.
  await poller.start(settings.refreshMs);
}

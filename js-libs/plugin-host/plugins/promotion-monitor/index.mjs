// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * promotion-monitor — where each repository's `agents` -> `dev` promotion
 * stands (milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * The phase model (`phases.mjs`) runs over the facts the GitHub GraphQL reader
 * (`github-graphql.mjs`) returns; the rows become a panel state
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
 * read at once. Owning sessions are not read: the Plugin Framework gives a
 * plugin no read of the server's session list yet (PMON-M3, operator decision
 * pending), so the Session column shows "—" and the two conditions that need
 * the owner (stale-stabilising with no owning session, a session awaiting
 * input) raise nothing; `sessions.mjs` holds the join for when a source
 * exists.
 *
 * For the live tests the host's environment may name recorded GitHub
 * responses (`AH_PLUGIN_HTTP_FIXTURES`, `fixture-reader.mjs`), read instead of
 * the network.
 *
 * Like every plugin it runs only when the server enables `experimental.plugins`
 * and the plugin is installed with its capabilities granted.
 *
 * Plain ESM JavaScript so it loads directly in a worker with no build step.
 */

import { byUrgency, classify } from './phases.mjs';
import { createGithubReader } from './github-graphql.mjs';
import { panelState, reduceEvent, withSessions } from './panel-state.mjs';
import { PANEL_ID, renderWeb } from './render-web.mjs';
import { renderTui } from './render-tui.mjs';
import { Poller, monitorSettings, sameRepos } from './settings.mjs';
import { recordingFromEnv, replayFetch } from './fixture-reader.mjs';
import { INBOX_CONTRIBUTION_ID, inboxChanges, inboxItems } from './inbox-items.mjs';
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
 * @property {{ fetchRepos(repos: string[]): Promise<Map<string, { facts: any, errors: string[] }>> }} [reader]
 *   the GitHub reader (default: the GraphQL reader with the `github_token` secret)
 * @property {(fn: () => void, ms: number) => unknown} [setTimer]
 * @property {(handle: unknown) => void} [clearTimer]
 * @property {() => number} [now]
 * @property {Record<string, string | undefined>} [env] the host's environment
 *   (default `process.env`), read for `AH_PLUGIN_HTTP_FIXTURES` only (see
 *   `fixture-reader.mjs`)
 * @property {() => Promise<readonly import('./sessions.mjs').PlainSession[]>} [readSessions]
 *   the server's sessions. The plugin host offers no such read yet (see the
 *   module comment), so in production this is absent and owning sessions stay
 *   unknown; the tests pass one to drive the join and the two session
 *   conditions through `activate`.
 */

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
  // A recording the host's environment selects (the live tests; never set in
  // production) replaces GitHub, and its capture clock replaces the wall clock,
  // so the phases are the ones the capture had.
  const recording = deps.reader ? null : recordingFromEnv(deps.env ?? process.env);
  const now = deps.now ?? (recording ? () => recording.clockMs : () => Date.now());

  // Owning sessions are known only once a read of them succeeded; with no
  // sessions source (production today) they stay unknown and the Session
  // column shows "—".
  let sessionsKnown = false;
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
    const { upserts, retracts, held } = inboxChanges(heldInbox, items);
    heldInbox = held;
    for (const item of upserts) ctx.upsertInbox?.(INBOX_CONTRIBUTION_ID, item);
    for (const id of retracts) ctx.retractInbox?.(INBOX_CONTRIBUTION_ID, id);
  };

  /**
   * The rows with their owning sessions, when a sessions source exists and
   * answers; sets `sessionsKnown` and returns a note for a failed read.
   *
   * @param {Awaited<ReturnType<typeof collectRows>>} rows
   * @returns {Promise<{ rows: typeof rows, note: string | null }>}
   */
  const attachSessions = async rows => {
    if (!deps.readSessions) {
      sessionsKnown = false;
      return { rows, note: null };
    }
    try {
      const sessions = await deps.readSessions();
      sessionsKnown = true;
      return { rows: withSessions(rows, joinSessions(settings.campaigns, sessions, now())), note: null };
    } catch (err) {
      // Unknown, not absent: the rows show "—" and no owner-dependent item is raised.
      sessionsKnown = false;
      const why = err instanceof Error ? err.message : String(err);
      return { rows, note: `Reading sessions failed: ${why}. Sessions show as unknown.` };
    }
  };
  /** @type {ReturnType<typeof createGithubReader> | undefined} */
  let reader = deps.reader;

  const refresh = async () => {
    const repos = settings.repos;
    if (!reader && recording) {
      reader = createGithubReader({ token: 'recorded', fetch: replayFetch(recording) });
    }
    if (!reader) {
      const token = ctx.secret('github_token');
      if (!token) {
        poller.stop();
        show(
          panelState({
            status: 'forge-error',
            message: 'The github_token secret is not granted.',
            sessionsKnown,
          }),
        );
        return;
      }
      reader = createGithubReader({ token });
    }
    // Only the first read shows the loading state; a refresh keeps the rows.
    if (state.rows.length === 0) {
      show(panelState({ status: 'loading', filter: state.filter, sessionsKnown }));
    }
    try {
      const { rows, note } = await attachSessions(await collectRows(reader, repos, now()));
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

  const poller = new Poller({
    run: refresh,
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
        (deps.readSessions &&
          JSON.stringify(previous.campaigns) !== JSON.stringify(settings.campaigns))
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

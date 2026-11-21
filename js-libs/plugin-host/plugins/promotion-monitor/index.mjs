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
 * below. Owning sessions and the inbox items (`inbox-items.mjs`) are wired in
 * PMON-M3; until then the Session column shows "—".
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
import { panelState, reduceEvent } from './panel-state.mjs';
import { PANEL_ID, renderWeb } from './render-web.mjs';
import { renderTui } from './render-tui.mjs';
import { Poller, monitorSettings, sameRepos } from './settings.mjs';
import { recordingFromEnv, replayFetch } from './fixture-reader.mjs';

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

  // Owning sessions are not read before PMON-M3, so every state says they are
  // unknown and the Session column shows "—".
  const sessionsKnown = false;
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
      const rows = await collectRows(reader, repos, now());
      show(
        panelState({
          rows,
          refreshedAt: new Date(now()).toISOString(),
          // The poller arms the next read at its interval once this run ends.
          nextRefreshAt: new Date(now() + poller.intervalMs).toISOString(),
          filter: state.filter,
          sessionsKnown,
        }),
      );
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
  };

  if (typeof ctx.onOptionsChanged === 'function') {
    ctx.onOptionsChanged((/** @type {Readonly<Record<string, unknown>>} */ options) => {
      const previous = settings;
      settings = monitorSettings(options);
      if (settings.repos.length === 0) {
        unconfigured();
      } else if (!poller.active) {
        void poller.start(settings.refreshMs);
      } else if (!sameRepos(previous, settings)) {
        poller.setInterval(settings.refreshMs);
        poller.refreshNow();
      } else {
        poller.setInterval(settings.refreshMs);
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

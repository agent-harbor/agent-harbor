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
 * renderers as StoryBook prototypes; polling is PMON-M2, owning sessions and
 * the inbox items (`inbox-items.mjs`) are wired in PMON-M3.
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
import { DEFAULT_TUI_BOX, renderTui } from './render-tui.mjs';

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
 * Push the panel's web and TUI frames for a state.
 *
 * The worker is not told its TUI box size (the host does not forward
 * `contribution/resize` to plugins yet; an open question in PMON-P1), so the
 * TUI frame is laid out for {@link DEFAULT_TUI_BOX}.
 *
 * @param {any} ctx the plugin context
 * @param {string} contributionId
 * @param {import('./panel-state.mjs').PanelState} state
 */
export function render(ctx, contributionId, state) {
  ctx.pushWebFrame(contributionId, renderWeb(state), 'outer');
  ctx.pushTuiFrame(contributionId, renderTui(state, DEFAULT_TUI_BOX));
}

export async function activate(ctx) {
  const contributionId = ctx.registerPanel({
    id: PANEL_ID,
    title: 'Promotions',
    minSize: { w: 40, h: 3 },
  });

  let state = panelState();
  const show = (/** @type {typeof state} */ next) => {
    state = next;
    render(ctx, contributionId, state);
  };

  ctx.onEvent((/** @type {unknown} */ event) => {
    const next = reduceEvent(state, event);
    if (next) show(next);
  });

  // The host has no plugin-options channel yet (open question in PMON-M1):
  // until it has, a host that hands the worker `options.repos` gets rows, and
  // any other host gets a frame saying so, without a network call.
  const repos = Array.isArray(ctx.options?.repos)
    ? ctx.options.repos.filter((/** @type {unknown} */ r) => typeof r === 'string')
    : [];
  if (repos.length === 0) {
    show(panelState({ message: 'No repositories configured.' }));
    return;
  }
  const token = ctx.secret('github_token');
  if (!token) {
    show(panelState({ status: 'forge-error', message: 'The github_token secret is not granted.' }));
    return;
  }
  show(panelState({ status: 'loading' }));
  try {
    const rows = await collectRows(createGithubReader({ token }), repos, Date.now());
    show(panelState({ rows, refreshedAt: new Date().toISOString(), filter: state.filter }));
  } catch (err) {
    show(
      panelState({
        status: 'forge-error',
        message: `Reading GitHub failed: ${err instanceof Error ? err.message : String(err)}`,
        filter: state.filter,
      }),
    );
  }
}

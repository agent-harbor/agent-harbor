// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * promotion-monitor — where each repository's `agents` -> `dev` promotion
 * stands (milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * PMON-M1 scope: the phase model (`phases.mjs`) over the facts the GitHub
 * GraphQL reader (`github-graphql.mjs`) returns, and a minimal panel listing
 * one line per repository. The full panel (columns, filter, polling) is PMON-M2;
 * owning sessions and inbox items are PMON-M3.
 *
 * Like every plugin it runs only when the server enables `experimental.plugins`
 * and the plugin is installed with its capabilities granted.
 *
 * Plain ESM JavaScript so it loads directly in a worker with no build step.
 */

import { byUrgency, classify } from './phases.mjs';
import { createGithubReader } from './github-graphql.mjs';

const PANEL = 'promotions';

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

/** Escape text for an HTML fragment. */
function escapeHtml(/** @type {unknown} */ s) {
  return String(s).replace(
    /[&<>"']/g,
    c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] ?? c,
  );
}

/** Drop control characters (ESC included) from text placed in an ANSI frame. */
function stripControls(/** @type {unknown} */ s) {
  // eslint-disable-next-line no-control-regex
  return String(s).replace(/[\u0000-\u001f\u007f-\u009f]/g, '');
}

/** One line per row: phase, repository, stabilisation branch. */
function lineOf(/** @type {any} */ row) {
  return [row.phase ?? row.unclassified, row.repo, row.stabilisation ?? '-'];
}

/**
 * Push the panel's web and TUI frames.
 *
 * @param {any} ctx the plugin context
 * @param {string} contributionId
 * @param {{ message?: string, rows?: any[] }} view
 */
export function render(ctx, contributionId, { message, rows = [] }) {
  const lines = rows.map(lineOf);
  const web =
    `<section data-ah-panel="${PANEL}"><h3>Promotions</h3>` +
    (message ? `<p class="message">${escapeHtml(message)}</p>` : '') +
    `<ul>${lines.map(l => `<li>${l.map(escapeHtml).join(' ')}</li>`).join('')}</ul></section>`;
  const tui =
    `\u001b[1mPromotions\u001b[0m` +
    (message ? `\r\n${stripControls(message)}` : '') +
    lines.map(l => `\r\n${l.map(stripControls).join('  ')}`).join('');
  ctx.pushWebFrame(contributionId, web, 'outer');
  ctx.pushTuiFrame(contributionId, tui);
}

export async function activate(ctx) {
  const contributionId = ctx.registerPanel({
    id: PANEL,
    title: 'Promotions',
    minSize: { w: 40, h: 3 },
  });

  // The host has no plugin-options channel yet (open question in PMON-M1):
  // until it has, a host that hands the worker `options.repos` gets rows, and
  // any other host gets a frame saying so, without a network call.
  const repos = Array.isArray(ctx.options?.repos)
    ? ctx.options.repos.filter((/** @type {unknown} */ r) => typeof r === 'string')
    : [];
  if (repos.length === 0) {
    render(ctx, contributionId, { message: 'No repositories configured.' });
    return;
  }
  const token = ctx.secret('github_token');
  if (!token) {
    render(ctx, contributionId, { message: 'The github_token secret is not granted.' });
    return;
  }
  try {
    const rows = await collectRows(createGithubReader({ token }), repos, Date.now());
    render(ctx, contributionId, { rows });
  } catch (err) {
    render(ctx, contributionId, {
      message: `Reading GitHub failed: ${err instanceof Error ? err.message : String(err)}`,
    });
  }
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The owning session of each repository: the server's running sessions joined
 * to repositories through the `campaigns` option (session description -> the
 * repositories it promotes, as `owner/name`).
 *
 * Until sessions carry an owner and labels (specs/Fleet-Monitoring.md, draft),
 * a session is tied to its campaign only by its description, which dotfiles
 * `fleet-campaign launch` sets to `<window>@<manager>`. This is the join of
 * dotfiles `bin/promotion-status` (`hub_sessions` and `main`), with its
 * ambiguities made deterministic:
 *
 *   - Several running sessions with one description: promotion-status keeps
 *     whichever the server listed last (a dict over the list). Here the most
 *     recently updated one owns the description, ties broken by the smaller id
 *     (code-unit order).
 *   - A repository listed under several descriptions: promotion-status keeps
 *     the description that comes last in the campaign file. Here the first
 *     description, in code-unit order, that has a running session owns it; when
 *     none has one, the first description in code-unit order (with no session).
 *   - Session ids are kept whole (promotion-status prints 8 characters, though
 *     its JSON keeps them whole) and idle hours unrounded (it rounds to 0.1 h).
 *
 * The plugin has no sessions source yet: reading the server's session list
 * needs a plugin read the Plugin Framework does not specify (`data.read` serves
 * the analytics rollup only; milestones/2026-11-04-Promotion-Monitor.milestones.org
 * PMON-M3, operator decision pending). This module is the join over a plain
 * session array, so once a source exists only the read is missing.
 *
 * Pure: no I/O, the current time passed in.
 */

import { canonicalRepo } from './panel-state.mjs';

/**
 * A server session as the join needs it.
 *
 * @typedef {object} PlainSession
 * @property {string} id the session id
 * @property {string | null | undefined} description `<window>@<manager>` for
 *   campaign launches
 * @property {string} [status] the session status; only `running` sessions own
 *   repositories (promotion-status lists `--status running`); absent means the
 *   source already listed running sessions only
 * @property {boolean} [awaitingInput] whether it waits for input
 * @property {string | null} [updatedAt] ISO-8601 time of its last update
 * @property {string | null} [host] the host its workspace runs on
 */

/** @typedef {import('./panel-state.mjs').RowSession} RowSession */

const MS_PER_HOUR = 3_600_000;

/** Plain code-unit order, as `phases.mjs` orders repository names. */
function compareCodeUnits(/** @type {string} */ a, /** @type {string} */ b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

/**
 * Milliseconds of an ISO time, or -Infinity when absent or unparsable (such a
 * session never wins over one with a time).
 *
 * @param {string | null | undefined} iso
 */
function timeMs(iso) {
  if (typeof iso !== 'string') return -Infinity;
  const t = Date.parse(iso);
  return Number.isNaN(t) ? -Infinity : t;
}

/**
 * The running session that owns each description: the most recently updated,
 * ties by the smaller id.
 *
 * @param {readonly PlainSession[]} sessions
 * @returns {Map<string, PlainSession>}
 */
export function sessionsByDescription(sessions) {
  /** @type {Map<string, PlainSession>} */
  const out = new Map();
  for (const s of sessions) {
    if (!s || typeof s.id !== 'string' || s.id.length === 0) continue;
    if (typeof s.description !== 'string' || s.description.length === 0) continue;
    if (s.status !== undefined && s.status !== 'running') continue;
    const held = out.get(s.description);
    if (
      !held ||
      timeMs(s.updatedAt) > timeMs(held.updatedAt) ||
      (timeMs(s.updatedAt) === timeMs(held.updatedAt) && compareCodeUnits(s.id, held.id) < 0)
    ) {
      out.set(s.description, s);
    }
  }
  return out;
}

/**
 * The row session for a description and its running session (if any).
 *
 * @param {string} description
 * @param {PlainSession | undefined} s
 * @param {number} nowMs
 * @returns {RowSession}
 */
function rowSession(description, s, nowMs) {
  if (!s) return { window: description, host: null, id: null };
  const updated = timeMs(s.updatedAt);
  return {
    window: description,
    host: typeof s.host === 'string' && s.host.length > 0 ? s.host : null,
    id: s.id,
    awaitingInput: s.awaitingInput === true,
    ...(Number.isFinite(updated) ? { idleHours: Math.max(0, (nowMs - updated) / MS_PER_HOUR) } : {}),
  };
}

/**
 * Join running sessions to repositories through the campaign map.
 *
 * Every repository of the map gets an entry, keyed `owner/name`: the session
 * that owns it, or `{ window, host: null, id: null }` when the description
 * that names it has no running session (promotion-status's "not on hub by
 * description"). A repository the map does not name gets no entry (no owner
 * is assigned, which the rows show as no session).
 *
 * @param {Readonly<Record<string, readonly string[]>>} campaigns description -> repositories
 * @param {readonly PlainSession[]} sessions the server's sessions
 * @param {number} nowMs
 * @returns {Map<string, RowSession>}
 */
export function joinSessions(campaigns, sessions, nowMs) {
  const running = sessionsByDescription(sessions);
  /** @type {Map<string, string[]>} repository -> the descriptions naming it */
  const named = new Map();
  for (const [description, repos] of Object.entries(campaigns ?? {})) {
    if (!Array.isArray(repos)) continue;
    for (const repo of repos) {
      if (typeof repo !== 'string') continue;
      const key = canonicalRepo(repo);
      const list = named.get(key) ?? [];
      if (!list.includes(description)) list.push(description);
      named.set(key, list);
    }
  }
  /** @type {Map<string, RowSession>} */
  const out = new Map();
  for (const [repo, descriptions] of named) {
    const ordered = descriptions.slice().sort(compareCodeUnits);
    const owner = ordered.find(d => running.has(d)) ?? /** @type {string} */ (ordered[0]);
    out.set(repo, rowSession(owner, running.get(owner), nowMs));
  }
  return out;
}

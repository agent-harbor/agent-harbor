// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion panel's state: the rows the renderers draw, plus what the
 * panel says about the reads that produced them (loading, forge error, hub
 * reachability, last refresh) and the phase filter.
 *
 * A row is what `classify` (`phases.mjs`) returns, with the owning session
 * attached. The same shape is what dotfiles `bin/promotion-status --json`
 * prints per repository, so a snapshot of that tool becomes a state through
 * {@link fromPromotionStatus} (the fixture the StoryBook prototypes and the
 * PMON-M4 equivalence check use).
 *
 * Everything here is pure: the renderers (`render-web.mjs`, `render-tui.mjs`)
 * and the inbox conditions (`inbox-items.mjs`) take a state and return text,
 * so the worker, the tests and the WebUI stories share them unchanged.
 */

import { PHASES, UNCLASSIFIED, byUrgency } from './phases.mjs';
import { parseRepo } from './forge-reader.mjs';

/**
 * @typedef {{
 *   number: number,
 *   state: string,
 *   url: string,
 *   checks: string | null,
 *   quietHours?: number | null,
 * }} RowPr
 *   `quietHours`: hours since the head's last push (`prQuietHours` in
 *   `phases.mjs`); null or absent when the facts lack the head commit date (a
 *   promotion-status snapshot, the 2026-11-04 capture).
 * @typedef {{ name: string, tipAgeHours: number, landed: boolean, pr: RowPr | null }} RowBranch
 * @typedef {{
 *   window: string,
 *   host: string | null,
 *   id: string | null,
 *   awaitingInput?: boolean,
 *   idleHours?: number,
 * }} RowSession
 *   The session the campaign map names for a repository. `id` is null when no
 *   running hub session carries that description (promotion-status prints
 *   "not on hub by description").
 * @typedef {{
 *   repo: string,
 *   phase: string | null,
 *   unclassified?: string,
 *   agentsAhead?: number,
 *   devAhead?: number,
 *   stabilisation?: string | null,
 *   pr?: RowPr | null,
 *   branches?: RowBranch[],
 *   session?: RowSession | null,
 *   errors?: string[],
 * }} Row
 * @typedef {'ready' | 'loading' | 'forge-error'} PanelStatus
 * @typedef {'reachable' | 'unreachable'} HubReachability
 * @typedef {{
 *   status: PanelStatus,
 *   rows: Row[],
 *   refreshedAt: string | null,
 *   nextRefreshAt: string | null,
 *   message: string | null,
 *   hub: HubReachability,
 *   hubName: string | null,
 *   filter: string | null,
 *   sessionsKnown: boolean,
 * }} PanelState
 *   `nextRefreshAt` is when the live panel reads again (null when it does not
 *   poll, as for a snapshot). `sessionsKnown` is false while owning sessions are
 *   not known (the live panel before its first sessions read succeeds, after a
 *   failed one, or on a host with no session source), so the renderers show the
 *   session as unknown ("—") rather than as "no session", and the inbox raises
 *   no new item that needs the owner (stale-stabilising with no owning session,
 *   awaiting input) and keeps those it holds.
 */

/** The panel statuses a state can carry. */
export const PANEL_STATUSES = Object.freeze(['ready', 'loading', 'forge-error']);

/** Every key a row can be filtered or counted by: the phases, then the two non-phases. */
export const PHASE_KEYS = Object.freeze([...PHASES, ...UNCLASSIFIED]);

/**
 * Short names for the per-phase counts, where a full phase name does not fit
 * (the narrow TUI band, the web filter chips keep the full name).
 */
export const PHASE_SHORT = Object.freeze({
  'anomaly-several-open': 'anomaly',
  'pr-red': 'red',
  'pr-closed-unmerged': 'closed',
  'step5-owed': 'step5',
  'stale-stabilising': 'stale',
  'pr-pending': 'pending',
  stabilising: 'stabilising',
  'pr-green': 'green',
  'to-promote': 'to-promote',
  'in-sync': 'in-sync',
  'no-agents-branch': 'no-agents',
  unknown: 'unknown',
});

/**
 * The tone each phase is drawn in: one of the UI kit's nine states
 * (specs/Design-System/UI-Kit.md § Tones), which the web renderer writes as
 * `ah-tone-<state>` and the TUI renderer as the same `ah-tui-kit` tone, so both
 * surfaces agree on what is urgent and follow the theme. `waiting` is a
 * phase that waits for someone's decision (a pull request closed without
 * merging); `active` is work under way (checks running), `queued` work open
 * but not yet a pull request, `paused` commits held on agents until someone
 * promotes them, `neutral` nothing to do. Ordered as {@link PHASE_KEYS}.
 */
export const PHASE_TONE = Object.freeze({
  'anomaly-several-open': 'error',
  'pr-red': 'error',
  'pr-closed-unmerged': 'waiting',
  'step5-owed': 'warning',
  'stale-stabilising': 'warning',
  'pr-pending': 'active',
  stabilising: 'queued',
  'pr-green': 'success',
  'to-promote': 'paused',
  'in-sync': 'neutral',
  'no-agents-branch': 'neutral',
  unknown: 'neutral',
});

/**
 * What each phase means, in a few words (the procedure step it maps onto, see
 * `phases.mjs`), for the phase chips' and tabs' tooltips. Ordered as {@link PHASE_KEYS}.
 */
export const PHASE_HINT = Object.freeze({
  'anomaly-several-open': 'more than one unlanded stabilisation branch',
  'pr-red': 'pull request into dev open, checks failing',
  'pr-closed-unmerged': 'pull request closed without merging',
  'step5-owed': 'dev has commits agents lacks (Step 5 skipped)',
  'stale-stabilising': 'stabilisation branch older than 48 h, no pull request',
  'pr-pending': 'pull request into dev open, no verdict from checks yet',
  stabilising: 'stabilisation branch open, no pull request yet',
  'pr-green': 'pull request into dev open, checks passing',
  'to-promote': 'agents is ahead, no stabilisation branch',
  'in-sync': 'agents holds nothing dev lacks',
  'no-agents-branch': 'no agents or dev branch',
  unknown: 'the forge returned no repository',
});

/**
 * The hint of a phase key (see {@link PHASE_HINT}), own properties only.
 *
 * @param {string} key
 * @returns {string}
 */
export function hintOf(key) {
  return Object.hasOwn(PHASE_HINT, key) ? PHASE_HINT[/** @type {keyof typeof PHASE_HINT} */ (key)] : '';
}

/**
 * Whether the repository's owning session waits for input.
 *
 * @param {Row} row
 * @returns {boolean}
 */
export function awaitsInput(row) {
  return row.session?.awaitingInput === true;
}

/**
 * The repositories that need someone now: a phase in the error or waiting
 * tone (several open branches, a red or closed pull request), or an owning
 * session that waits for input.
 *
 * @param {Row[]} rows
 * @returns {number}
 */
export function needsSomeone(rows) {
  return rows.filter(r => {
    const tone = toneOf(phaseKey(r));
    return tone === 'error' || tone === 'waiting' || awaitsInput(r);
  }).length;
}

/**
 * The key a row is counted and filtered under: its phase, or why it has none.
 *
 * @param {Row} row
 * @returns {string}
 */
export function phaseKey(row) {
  return row.phase ?? row.unclassified ?? 'unknown';
}

/**
 * The tone of a phase key (see {@link PHASE_TONE}); a key that is not one of
 * {@link PHASE_KEYS} (a row built by hand with a bad phase) is neutral. Own
 * properties only, so a key such as `constructor` cannot reach the prototype.
 *
 * @param {string} key
 * @returns {string}
 */
export function toneOf(key) {
  return Object.hasOwn(PHASE_TONE, key) ? PHASE_TONE[/** @type {keyof typeof PHASE_TONE} */ (key)] : 'neutral';
}

/**
 * Build a panel state. Rows are ordered by urgency here, once, so every
 * renderer shows them in promotion-status's order. A filter that names no
 * phase is dropped rather than hiding every row.
 *
 * @param {{
 *   rows?: Row[],
 *   status?: PanelStatus,
 *   refreshedAt?: string | null,
 *   nextRefreshAt?: string | null,
 *   message?: string | null,
 *   hub?: HubReachability,
 *   hubName?: string | null,
 *   filter?: string | null,
 *   sessionsKnown?: boolean,
 * }} [init]
 * @returns {PanelState}
 */
export function panelState(init = {}) {
  const status = init.status ?? 'ready';
  if (!PANEL_STATUSES.includes(status)) {
    throw new TypeError(`promotion-monitor: unknown panel status "${String(status)}"`);
  }
  return {
    status,
    rows: byUrgency(init.rows ?? []),
    refreshedAt: init.refreshedAt ?? null,
    nextRefreshAt: init.nextRefreshAt ?? null,
    message: init.message ?? null,
    hub: init.hub === 'unreachable' ? 'unreachable' : 'reachable',
    hubName: init.hubName ?? null,
    filter: normaliseFilter(init.filter ?? null),
    sessionsKnown: init.sessionsKnown !== false,
  };
}

/**
 * @param {string | null} filter
 * @returns {string | null}
 */
function normaliseFilter(filter) {
  return filter !== null && PHASE_KEYS.includes(filter) ? filter : null;
}

/**
 * The same state with another phase filter (`null` or `'all'` clears it).
 *
 * @param {PanelState} state
 * @param {string | null} filter
 * @returns {PanelState}
 */
export function withFilter(state, filter) {
  return { ...state, filter: filter === 'all' ? null : normaliseFilter(filter) };
}

/**
 * The rows the filter lets through, in urgency order.
 *
 * @param {PanelState} state
 * @returns {Row[]}
 */
export function visibleRows(state) {
  const { filter } = state;
  return filter === null ? state.rows : state.rows.filter(r => phaseKey(r) === filter);
}

/**
 * How many rows each phase holds, in urgency order, phases with no row left
 * out.
 *
 * @param {Row[]} rows
 * @returns {{ key: string, count: number }[]}
 */
export function phaseCounts(rows) {
  /** @type {Map<string, number>} */
  const counts = new Map();
  for (const r of rows) counts.set(phaseKey(r), (counts.get(phaseKey(r)) ?? 0) + 1);
  return PHASE_KEYS.filter(k => counts.has(k)).map(key => ({ key, count: counts.get(key) ?? 0 }));
}

/**
 * Attach the owning session to each row. `sessionsByRepo` is keyed by the
 * repository as the campaign map writes it (`owner/name`); a row whose
 * repository is a bare name (in `metacraft-labs`, see `parseRepo`) is looked up
 * under its `owner/name` too. `sessions.mjs` `joinSessions` builds the map.
 *
 * @param {Row[]} rows
 * @param {ReadonlyMap<string, RowSession | null>} sessionsByRepo
 * @returns {Row[]}
 */
export function withSessions(rows, sessionsByRepo) {
  return rows.map(r => ({
    ...r,
    session: sessionsByRepo.get(r.repo) ?? sessionsByRepo.get(canonicalRepo(r.repo)) ?? null,
  }));
}

/**
 * A repository spec as `owner/name` (a bare name is in `metacraft-labs`), or
 * the spec unchanged when it is not one.
 *
 * @param {string} spec
 * @returns {string}
 */
export function canonicalRepo(spec) {
  try {
    const { owner, name } = parseRepo(spec);
    return `${owner}/${name}`;
  } catch {
    return spec;
  }
}

/**
 * A `promotion-status --json` snapshot as a panel state.
 *
 * promotion-status prints `unknown` and `no-agents-branch` in the phase field;
 * here they become `phase: null` with `unclassified` set, as `classify` returns
 * them. A phase this plugin does not know is kept as `unknown` with an error
 * naming it, so a newer tool's output still renders. The snapshot carries no
 * capture time, so the caller supplies `refreshedAt`.
 *
 * @param {unknown} snapshot the parsed JSON: `{ server, repos: [...] }`
 * @param {{ refreshedAt?: string | null }} [options]
 * @returns {PanelState}
 */
export function fromPromotionStatus(snapshot, options = {}) {
  const s = /** @type {{ server?: unknown, repos?: unknown }} */ (snapshot ?? {});
  if (typeof s !== 'object' || !Array.isArray(s.repos)) {
    throw new TypeError('promotion-monitor: a promotion-status snapshot needs a "repos" array');
  }
  const rows = s.repos.map((/** @type {any} */ r, /** @type {number} */ i) => {
    if (!r || typeof r.repo !== 'string') {
      throw new TypeError(`promotion-monitor: snapshot row ${i} has no "repo" name`);
    }
    return rowFromSnapshot(r);
  });
  return panelState({
    rows,
    refreshedAt: options.refreshedAt ?? null,
    hubName: typeof s.server === 'string' ? s.server : null,
  });
}

/**
 * @param {any} r one promotion-status row
 * @returns {Row}
 */
function rowFromSnapshot(r) {
  const session = r.session
    ? {
        window: String(r.session.window),
        host: r.session.host ?? null,
        id: r.session.id ?? null,
        ...(typeof r.session.awaitingInput === 'boolean'
          ? { awaitingInput: r.session.awaitingInput }
          : {}),
        ...(typeof r.session.idleHours === 'number' ? { idleHours: r.session.idleHours } : {}),
      }
    : null;
  if (UNCLASSIFIED.includes(r.phase)) {
    return { repo: r.repo, phase: null, unclassified: r.phase, session };
  }
  if (!PHASES.includes(r.phase)) {
    return {
      repo: r.repo,
      phase: null,
      unclassified: 'unknown',
      session,
      errors: [`promotion-status phase "${String(r.phase)}" is not one this plugin knows`],
    };
  }
  return {
    repo: r.repo,
    phase: r.phase,
    agentsAhead: r.agentsAhead,
    devAhead: r.devAhead,
    stabilisation: r.stabilisation ?? null,
    pr: r.pr ?? null,
    branches: Array.isArray(r.branches) ? r.branches : [],
    session,
  };
}

// ---- shared formatting -------------------------------------------------------

/**
 * The GitHub web addresses of a repository row. A repository spec the reader
 * would reject yields null, so a malformed row renders without links instead
 * of failing the whole frame.
 *
 * @param {string} spec `name` or `owner/name`
 */
export function githubUrls(spec) {
  let owner;
  let name;
  try {
    ({ owner, name } = parseRepo(spec));
  } catch {
    return null;
  }
  const base = `https://github.com/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;
  return {
    repo: base,
    /** The branch list filtered to stabilisation branches. */
    stabilisationBranches: `${base}/branches/all?query=agents-to-dev-`,
    /** What `dev` holds that `agents` lacks (Step 5's merge). */
    devNotInAgents: `${base}/compare/agents...dev`,
    branch: (/** @type {string} */ b) => `${base}/tree/${b.split('/').map(encodeURIComponent).join('/')}`,
  };
}

/**
 * A pull request's address when it is safe to link: an absolute `https:` URL.
 * The URL comes from the forge (or a snapshot file), so anything else
 * (`javascript:`, `data:`, a relative path, an unparsable string) is not
 * linked, and the renderers show the pull request number as plain text.
 *
 * @param {unknown} url
 * @returns {string | null} the URL as given, or null
 */
export function httpsUrl(url) {
  if (typeof url !== 'string') return null;
  try {
    return new URL(url).protocol === 'https:' ? url : null;
  } catch {
    return null;
  }
}

/**
 * The WebUI address of a hub session (the Task Details route).
 *
 * @param {string} id
 */
export function sessionHref(id) {
  return `/tasks/${encodeURIComponent(id)}`;
}

/**
 * The age of a stabilisation branch, the row's own when it has one.
 *
 * @param {Row} row
 * @returns {number | null} hours, or null when the row has no such branch
 */
export function stabilisationAgeHours(row) {
  if (!row.stabilisation) return null;
  const b = (row.branches ?? []).find(x => x.name === row.stabilisation);
  return b ? b.tipAgeHours : null;
}

/**
 * Hours as a short duration: minutes under an hour, hours under two days,
 * days after that.
 *
 * @param {number | null | undefined} hours
 * @returns {string}
 */
export function formatAge(hours) {
  if (hours === null || hours === undefined || !Number.isFinite(hours)) return 'unknown time';
  if (hours < 1) return `${Math.max(0, Math.round(hours * 60))} min`;
  if (hours < 48) return `${Math.round(hours)} h`;
  return `${Math.round(hours / 24)} d`;
}

/**
 * An ISO timestamp as `YYYY-MM-DD HH:MM UTC`, or null when it does not parse.
 *
 * @param {string | null} iso
 * @returns {string | null}
 */
export function formatUtc(iso) {
  if (!iso) return null;
  const t = new Date(iso);
  if (Number.isNaN(t.getTime())) return null;
  return `${t.toISOString().slice(0, 16).replace('T', ' ')} UTC`;
}

/**
 * What a check rollup state means for the reader: SUCCESS passes, FAILURE and
 * ERROR fail (as `classify` reads them), anything else is still running, and
 * null means the head commit has no checks. The tone is a UI kit state.
 *
 * @param {string | null | undefined} checks
 * @returns {{ label: string, tone: string }}
 */
export function checksVerdict(checks) {
  if (checks === 'SUCCESS') return { label: 'passing', tone: 'success' };
  if (checks === 'FAILURE' || checks === 'ERROR') return { label: 'failing', tone: 'error' };
  if (checks === null || checks === undefined) return { label: 'no checks', tone: 'neutral' };
  return { label: 'running', tone: 'active' };
}

/** The `data-ah-action` name prefix of the phase chips (`filter:<phase>`, `filter:all`). */
export const FILTER_ACTION = 'filter';

/**
 * The state after a `contribution/event` from the panel, or null when the
 * event changes nothing. A phase chip sets the filter; the pull request and
 * session links open by their own `href`, so their actions change nothing.
 *
 * @param {PanelState} state
 * @param {unknown} event
 * @returns {PanelState | null}
 */
export function reduceEvent(state, event) {
  const e = /** @type {{ type?: unknown, name?: unknown }} */ (event ?? {});
  const prefix = `${FILTER_ACTION}:`;
  if (e.type === 'action' && typeof e.name === 'string' && e.name.startsWith(prefix)) {
    return withFilter(state, e.name.slice(prefix.length));
  }
  return null;
}

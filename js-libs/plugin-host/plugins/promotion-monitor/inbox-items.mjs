// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The inbox items the promotion monitor raises for what needs someone
 * (PMON-M3's conditions), as typed item data for `ctx.upsertInbox`:
 *
 *   anomaly-several-open        more than one unlanded branch: report it (Step 1)
 *   step5-owed                  dev has commits agents lacks: merge back (Step 5)
 *   pr-closed-unmerged          the pull request was closed: retire or reopen
 *   pr-red                      checks red AND no push for `redQuietHours`
 *   stale-stabilising           no owning session is working on it (raised only
 *                               once sessions are read: before that the owner is
 *                               unknown, not absent)
 *   awaiting-input              the owning session waits for input (one item per session)
 *
 * The host owns the card (LivePluginInbox renders title, urgency and actions;
 * `InboxModel` in `src/inbox.ts` sanitizes and orders them), so the plugin
 * supplies data only. The host HTML-escapes titles and the card shows them as
 * text, so titles avoid `&`, `<`, `>`, quotes and apostrophes, which would show
 * as entities; the host also cuts titles at 120 characters, so the essential
 * words come first.
 *
 * Each item id is stable for its condition and subject (`<condition>:<repo>`,
 * `awaiting-input:<session id>`), so re-raising upserts the same item and a
 * cleared condition is a retraction by that id: {@link inboxChanges} computes
 * both from the items held and the items raised now, and `index.mjs` sends them
 * as `inbox/upsert` / `inbox/retract` (specs/Plugin-Framework.md § Extension
 * Points, `inbox-item`).
 *
 * While owning sessions are unknown (a failed sessions read), the two
 * owner-dependent conditions cannot be decided either way: an item of theirs
 * already held is kept ({@link heldWhileSessionsUnknown}), neither re-raised
 * nor retracted, except a `stale-stabilising` item whose repository GitHub
 * shows is no longer stale-stabilising.
 *
 * Pure: `inboxItems(state, options)`, `heldWhileSessionsUnknown(state, held)`
 * and `inboxChanges(held, items, keep)` return data and read nothing else.
 */

import {
  formatAge,
  githubUrls,
  httpsUrl,
  sessionHref,
  stabilisationAgeHours,
} from './panel-state.mjs';

/** @typedef {import('./panel-state.mjs').PanelState} PanelState */
/** @typedef {import('./panel-state.mjs').Row} Row */
/**
 * @typedef {{
 *   id: string,
 *   kind: string,
 *   title: string,
 *   body: string,
 *   urgency: 'critical' | 'high' | 'normal' | 'low',
 *   state: 'pending',
 *   actions: { id: string, label: string, kind: 'open', href: string }[],
 * }} PromotionInboxItem
 */

/** The inbox `contribution` id suffix the items are upserted under (`contributes.inboxItems[].id`). */
export const INBOX_CONTRIBUTION = 'promotion-needs';

/** The fully qualified inbox contribution id (`<plugin id>:<inbox id>`). */
export const INBOX_CONTRIBUTION_ID = `promotion-monitor:${INBOX_CONTRIBUTION}`;

/** Default quiet time after which a red pull request raises an item (hours). */
export const DEFAULT_RED_QUIET_HOURS = 6;

/** The conditions, in the order the items are listed. */
export const CONDITIONS = Object.freeze([
  'awaiting-input',
  'anomaly-several-open',
  'pr-red',
  'pr-closed-unmerged',
  'step5-owed',
  'stale-stabilising',
]);

/**
 * @param {string} label
 * @param {string} href
 */
function openAction(label, href) {
  return { id: 'open', label, kind: /** @type {const} */ ('open'), href };
}

/**
 * The "Open pull request" action, or none when the pull request's address is
 * not an https URL (see `httpsUrl`): the item still says what needs doing.
 *
 * @param {{ url: string }} pr
 */
function prActions(pr) {
  const href = httpsUrl(pr.url);
  return href ? [openAction('Open pull request', href)] : [];
}

/**
 * @param {number} n
 * @param {string} one
 * @param {string} many
 */
function plural(n, one, many) {
  return `${n} ${n === 1 ? one : many}`;
}

/**
 * How long a red pull request has gone without a push, in hours: the reader's
 * head commit time (`pr.quietHours`, see `prQuietHours` in `phases.mjs`), or,
 * for a row that lacks it (a promotion-status snapshot, a capture taken before
 * the reader asked for it), the stabilisation branch's age, which is the same
 * commit's date bounded by the branch's name date.
 *
 * @param {Row} row
 * @returns {number | null}
 */
export function prQuietHours(row) {
  const q = row.pr?.quietHours;
  return typeof q === 'number' && !Number.isNaN(q) ? q : stabilisationAgeHours(row);
}

/**
 * The item a repository row raises, if any. Rows without a phase raise none:
 * their trouble is the read, which the panel reports.
 *
 * @param {Row} row
 * @param {PanelState} state
 * @param {number} redQuietHours
 * @returns {PromotionInboxItem | null}
 */
function rowItem(row, state, redQuietHours) {
  const urls = githubUrls(row.repo);
  const repo = row.repo;
  switch (row.phase) {
    case 'anomaly-several-open': {
      const open = (row.branches ?? []).filter(b => !b.landed);
      return {
        id: `anomaly-several-open:${repo}`,
        kind: 'promotion.anomaly-several-open',
        title: `${repo}: ${plural(open.length, 'unlanded promotion branch', 'unlanded promotion branches')}; report them (Step 1)`,
        body: `Unlanded: ${open.map(b => b.name).join(', ')}. The procedure allows one stabilisation branch at a time.`,
        urgency: 'high',
        state: 'pending',
        actions: urls ? [openAction('Open branches', urls.stabilisationBranches)] : [],
      };
    }
    case 'pr-red': {
      if (!row.pr) return null;
      const quiet = prQuietHours(row);
      // Red checks right after a push are someone at work; only a red pull
      // request nobody has pushed to for a while needs attention.
      if (quiet === null || quiet < redQuietHours) return null;
      return {
        id: `pr-red:${repo}`,
        kind: 'promotion.pr-red',
        title: `${repo}: PR #${row.pr.number} checks are red, no push for ${formatAge(quiet)}`,
        body: `Branch ${row.stabilisation ?? ''} into dev.`,
        urgency: 'high',
        state: 'pending',
        actions: prActions(row.pr),
      };
    }
    case 'pr-closed-unmerged': {
      if (!row.pr) return null;
      return {
        id: `pr-closed-unmerged:${repo}`,
        kind: 'promotion.pr-closed-unmerged',
        title: `${repo}: PR #${row.pr.number} was closed unmerged; retire the branch or reopen the PR`,
        body: `Branch ${row.stabilisation ?? ''} is still unlanded.`,
        urgency: 'high',
        state: 'pending',
        actions: prActions(row.pr),
      };
    }
    case 'step5-owed': {
      const n = row.devAhead ?? 0;
      return {
        id: `step5-owed:${repo}`,
        kind: 'promotion.step5-owed',
        title: `${repo}: dev has ${plural(n, 'commit', 'commits')} agents lacks; merge dev back into agents (Step 5)`,
        body: 'A promotion landed without its Step 5 merge back into agents.',
        urgency: 'normal',
        state: 'pending',
        actions: urls ? [openAction('Compare dev with agents', urls.devNotInAgents)] : [],
      };
    }
    case 'stale-stabilising': {
      // Without the hub, or before sessions are read at all, the owner is
      // unknown, not absent: raise nothing.
      if (!state.sessionsKnown || state.hub === 'unreachable' || row.session?.id) return null;
      const age = stabilisationAgeHours(row);
      return {
        id: `stale-stabilising:${repo}`,
        kind: 'promotion.stale-stabilising',
        title: `${repo}: ${row.stabilisation ?? 'stabilisation branch'} idle ${formatAge(age)}, no session owns it; retire or resume`,
        body: row.session
          ? `The campaign names ${row.session.window}, which is not running on the hub.`
          : 'No campaign session is assigned to this repository.',
        urgency: 'normal',
        state: 'pending',
        actions:
          urls && row.stabilisation ? [openAction('Open branch', urls.branch(row.stabilisation))] : [],
      };
    }
    default:
      return null;
  }
}

/**
 * One item per owning session that awaits input, listing the repositories it
 * holds.
 *
 * @param {PanelState} state
 * @returns {PromotionInboxItem[]}
 */
function awaitingItems(state) {
  /** @type {Map<string, { session: NonNullable<Row['session']>, repos: string[] }>} */
  const bySession = new Map();
  for (const row of state.rows) {
    const s = row.session;
    if (!s?.id || !s.awaitingInput) continue;
    const entry = bySession.get(s.id) ?? { session: s, repos: [] };
    entry.repos.push(row.repo);
    bySession.set(s.id, entry);
  }
  return [...bySession.values()].map(({ session: s, repos }) => ({
    id: `awaiting-input:${s.id}`,
    kind: 'promotion.awaiting-input',
    title:
      `Session ${s.window}${s.host ? ` on ${s.host}` : ''} awaits input` +
      (typeof s.idleHours === 'number' ? ` (idle ${formatAge(s.idleHours)})` : ''),
    body: `It owns ${repos.join(', ')}.`,
    urgency: 'critical',
    state: 'pending',
    actions: [openAction('Open session', sessionHref(/** @type {string} */ (s.id)))],
  }));
}

/**
 * Every item the state raises, ordered by condition (see {@link CONDITIONS})
 * and then by the rows' urgency order. A state that is not `ready` raises
 * none: its rows are stale or absent.
 *
 * @param {PanelState} state
 * @param {{ redQuietHours?: number }} [options]
 * @returns {PromotionInboxItem[]}
 */
export function inboxItems(state, options = {}) {
  if (state.status !== 'ready') return [];
  const redQuietHours = options.redQuietHours ?? DEFAULT_RED_QUIET_HOURS;
  const items = [...awaitingItems(state)];
  for (const row of state.rows) {
    const item = rowItem(row, state, redQuietHours);
    if (item) items.push(item);
  }
  const rank = (/** @type {PromotionInboxItem} */ i) =>
    CONDITIONS.indexOf(i.kind.replace(/^promotion\./, ''));
  // Array.prototype.sort is stable, so rows keep their urgency order within a condition.
  return items.sort((a, b) => rank(a) - rank(b));
}

/**
 * The held owner-dependent items to keep as they are because the state does
 * not know the owners (`sessionsKnown` false, or the hub unreachable): every
 * held `awaiting-input:` item, and every held `stale-stabilising:<repo>` item
 * whose repository is still stale-stabilising in the state's rows. Empty when
 * the owners are known (then the items raised decide) or the state is not
 * ready (its rows are stale or absent, and no item is decided from it).
 *
 * @param {PanelState} state
 * @param {ReadonlyMap<string, string>} held item id -> the JSON text of the item last upserted
 * @returns {Map<string, string>}
 */
export function heldWhileSessionsUnknown(state, held) {
  /** @type {Map<string, string>} */
  const keep = new Map();
  if (state.status !== 'ready' || (state.sessionsKnown && state.hub !== 'unreachable')) return keep;
  const stale = new Set(state.rows.filter(r => r.phase === 'stale-stabilising').map(r => r.repo));
  for (const [id, text] of held) {
    if (id.startsWith('awaiting-input:')) keep.set(id, text);
    else if (id.startsWith('stale-stabilising:') && stale.has(id.slice('stale-stabilising:'.length))) {
      keep.set(id, text);
    }
  }
  return keep;
}

/**
 * What to send so the inbox holds exactly `items` plus the held items in
 * `keep`: an upsert for every item that is new or differs from the one held
 * (its JSON text), and a retraction for every held id neither raised nor
 * kept, i.e. a condition that cleared. An unchanged item is not sent again,
 * so a refresh that changes nothing sends nothing; a kept item is not sent at
 * all (an item raised now wins over a kept one of the same id).
 *
 * @param {ReadonlyMap<string, string>} held item id -> the JSON text of the item last upserted
 * @param {PromotionInboxItem[]} items the items raised now (ids unique)
 * @param {ReadonlyMap<string, string>} [keep] held items to keep unsent (see {@link heldWhileSessionsUnknown})
 * @returns {{ upserts: PromotionInboxItem[], retracts: string[], held: Map<string, string> }}
 *   `held` is what the inbox holds once they are sent
 */
export function inboxChanges(held, items, keep = new Map()) {
  /** @type {Map<string, string>} */
  const next = new Map(keep);
  const upserts = [];
  for (const item of items) {
    const text = JSON.stringify(item);
    next.set(item.id, text);
    if (held.get(item.id) !== text) upserts.push(item);
  }
  const retracts = [...held.keys()].filter(id => !next.has(id));
  return { upserts, retracts, held: next };
}

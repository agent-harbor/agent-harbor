// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The inbox items the cloud-fit monitor raises (specs/Workspace-Cloud-Fit-Monitor.md
 * § Inbox items):
 *
 *   over-target:<key>      the repository does not fit one of the target tiers
 *   regressed:<key>        a figure grew past the regression threshold
 *   needs-measurement      one summary item: the stale and unmeasured repositories
 *
 * The host owns the card (title, urgency, actions) and HTML-escapes the
 * title, so titles avoid `&`, `<`, `>`, quotes and apostrophes, and put the
 * essential words first (the host cuts at 120 characters). Ids are stable for
 * their condition, so re-raising upserts the same item and a cleared
 * condition retracts it ({@link inboxChanges}, as the promotion monitor's).
 *
 * Pure: `inboxItems(state)` and `inboxChanges(held, items)` return data.
 */

import { formatBytes } from './fit.mjs';
import { figureLabel, fitOf, httpsUrl, needingMeasurement, shortCommit } from './panel-state.mjs';

/** @typedef {import('./panel-state.mjs').PanelState} PanelState */
/**
 * @typedef {{
 *   id: string,
 *   kind: string,
 *   title: string,
 *   body: string,
 *   urgency: 'critical' | 'high' | 'normal' | 'low',
 *   state: 'pending',
 *   actions: { id: string, label: string, kind: 'open', href: string }[],
 * }} CloudFitInboxItem
 */

/** The inbox contribution id suffix (`contributes.inboxItems[].id`). */
export const INBOX_CONTRIBUTION = 'cloud-fit-needs';

/** The fully qualified inbox contribution id. */
export const INBOX_CONTRIBUTION_ID = `cloud-fit-monitor:${INBOX_CONTRIBUTION}`;

/** The most repositories the needs-measurement body names. */
const MAX_LISTED = 20;

/** Text safe in a host-escaped title: no characters that show as entities. @param {string} s */
const plain = s => s.replace(/[&<>"']/g, '');

/** An "Open repository" action when the URL is https. @param {string | undefined} url */
function openActions(url) {
  const href = httpsUrl(url);
  return href ? [{ id: 'open', label: 'Open repository', kind: /** @type {const} */ ('open'), href }] : [];
}

/**
 * The items a state raises, in a stable order.
 *
 * @param {PanelState} state
 * @returns {CloudFitInboxItem[]}
 */
export function inboxItems(state) {
  /** @type {CloudFitInboxItem[]} */
  const items = [];
  const targets = state.tiers.filter(t => state.targetTiers.includes(t.id));
  for (const row of state.rows) {
    const over = targets
      .map(t => ({ t, f: fitOf(row, t.id) }))
      .filter(x => x.f?.verdict === 'does-not-fit');
    if (over.length > 0) {
      const first = over[0];
      const f = /** @type {import('./fit.mjs').FitResult} */ (first?.f);
      const b = f.bottleneck;
      const what = b
        ? `${b.dimension} ${formatBytes(b.dimension === 'disk' ? (f.disk.need ?? f.disk.lowerBound) : f.memory.need)} of ${formatBytes(b.dimension === 'disk' ? f.disk.capacity : f.memory.capacity)}`
        : '';
      items.push({
        id: `over-target:${row.key}`,
        kind: 'cloud-fit.over-target',
        title: plain(`${row.repo} does not fit ${first?.t.name ?? ''}${what ? `: ${what}` : ''}`),
        body: plain(
          over
            .map(({ t, f: r }) => {
              const bn = r?.bottleneck;
              return `${t.name}: ${bn ? `${bn.label} ${formatBytes(bn.bytes)} (${bn.dimension})` : 'over'}`;
            })
            .join('; '),
        ),
        urgency: 'normal',
        state: 'pending',
        actions: openActions(row.url),
      });
    }
  }
  for (const row of state.rows) {
    const top = row.regressions[0];
    if (!top) continue;
    items.push({
      id: `regressed:${row.key}`,
      kind: 'cloud-fit.regressed',
      title: plain(`${row.repo} grew: ${figureLabel(top.figure)} +${Math.round(top.pct)} percent since ${shortCommit(top.fromCommit)}`),
      body: plain(
        row.regressions
          .map(r => `${figureLabel(r.figure)} ${formatBytes(r.from)} to ${formatBytes(r.to)} (${shortCommit(r.fromCommit)} to ${shortCommit(r.toCommit)})`)
          .join('; '),
      ),
      urgency: 'low',
      state: 'pending',
      actions: openActions(row.url),
    });
  }
  const need = needingMeasurement(state);
  if (need.length > 0) {
    const stale = need.filter(r => r.freshness.state === 'stale');
    const unmeasured = need.filter(r => r.freshness.state === 'unmeasured');
    const names = (/** @type {typeof need} */ rows) =>
      rows.slice(0, MAX_LISTED).map(r => r.repo).join(', ') + (rows.length > MAX_LISTED ? `, and ${rows.length - MAX_LISTED} more` : '');
    items.push({
      id: 'needs-measurement',
      kind: 'cloud-fit.needs-measurement',
      title: plain(
        `${need.length} ${need.length === 1 ? 'repository needs' : 'repositories need'} a cloud-fit measurement (${stale.length} stale, ${unmeasured.length} unmeasured)`,
      ),
      body: plain(
        [
          stale.length ? `Stale: ${names(stale)}.` : '',
          unmeasured.length ? `Unmeasured: ${names(unmeasured)}.` : '',
          'Measure with: ah-cloud-fit measure --checkout PATH --build COMMAND --test COMMAND',
        ]
          .filter(Boolean)
          .join(' '),
      ),
      urgency: 'low',
      state: 'pending',
      actions: [],
    });
  }
  return items;
}

/**
 * What to send so the inbox holds exactly `items`: an upsert for every item
 * new or changed (its JSON text), a retraction for every held id not raised
 * now. An unchanged item is not sent again.
 *
 * @param {ReadonlyMap<string, string>} held item id -> JSON text last upserted
 * @param {CloudFitInboxItem[]} items
 * @returns {{ upserts: CloudFitInboxItem[], retracts: string[], held: Map<string, string> }}
 */
export function inboxChanges(held, items) {
  /** @type {Map<string, string>} */
  const next = new Map();
  const upserts = [];
  for (const item of items) {
    const text = JSON.stringify(item);
    next.set(item.id, text);
    if (held.get(item.id) !== text) upserts.push(item);
  }
  const retracts = [...held.keys()].filter(id => !next.has(id));
  return { upserts, retracts, held: next };
}

// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The per-user activity feed host model for `activity-feed` contributions (X3,
 * **commercial** tier), realized on the JS host so the live WebUI activity feed
 * (X7b) can serve host-ordered, host-sanitized activity cards. Mirrors the Rust
 * `ah_plugin_protocol::activity::build_activity_feed`:
 *
 *   1. **Tier gating.** The feed is built only on a commercial deployment. On OSS
 *      the `producer` is **never invoked** — the payload is never fetched, exactly
 *      as the WebUI never fetches the `promptFeed`/`commercialAnalytics` payload
 *      when the capability is off. This is the *never loaded/fetched* guarantee.
 *   2. **Host-owned ordering + sanitization.** The plugin never controls where its
 *      item sorts; the host orders by `(sortKey, ts, id)` and sanitizes every
 *      item's text (extending the `activity_feed_sanitization` discipline to
 *      plugin content).
 */

import { sanitizeItemText, type Deployment } from './extension-points.js';

/** A raw activity item as a commercial plugin contributes it. */
export interface ActivityItemData {
  id?: string;
  kind: string;
  sortKey: number;
  ts: number;
  title: string;
  body?: string;
  links?: { label: string; href: string }[];
}

/** One activity card after host sanitization + ordering resolution. */
export interface ActivityCard {
  contributionId: string;
  id: string;
  kind: string;
  /** Host-sanitized, safe-on-both-surfaces title. */
  title: string;
  /** Host-sanitized body. */
  body: string;
  links: { label: string; href: string }[];
  sortKey: number;
  ts: number;
}

const TITLE_WIDTH = 120;
const BODY_WIDTH = 500;

function sanitizeOne(contributionId: string, raw: ActivityItemData): ActivityCard {
  const id = raw.id ?? `${contributionId}:${raw.kind}:${raw.ts}`;
  return {
    contributionId,
    id,
    kind: raw.kind,
    title: sanitizeItemText(raw.title, TITLE_WIDTH),
    body: sanitizeItemText(raw.body ?? '', BODY_WIDTH),
    links: (raw.links ?? []).map(l => ({
      label: sanitizeItemText(l.label, 120),
      href: l.href,
    })),
    sortKey: raw.sortKey,
    ts: raw.ts,
  };
}

/**
 * Build the per-user activity feed for a deployment.
 *
 * On a **commercial** deployment the `producer` is invoked to fetch the plugin's
 * items, which are then sanitized and ordered by the host. On an **OSS**
 * deployment the producer is **never called** and `undefined` is returned — the
 * payload is never fetched (a distinct state from an empty commercial feed).
 */
export function buildActivityFeed(
  deployment: Deployment,
  producer: () => { contributionId: string; item: ActivityItemData }[],
): ActivityCard[] | undefined {
  // TIER GATE — short-circuit BEFORE the producer runs, so nothing is fetched on
  // OSS (mirrors `createResource(commercialEnabled, …)`).
  if (deployment !== 'commercial') return undefined;
  const items = producer().map(p => sanitizeOne(p.contributionId, p.item));
  // HOST-OWNED ORDERING — the plugin's sortKey is a hint folded into a total
  // order with ts and id as stable tiebreaks; the plugin never controls the slot.
  items.sort((a, b) => a.sortKey - b.sortKey || a.ts - b.ts || a.id.localeCompare(b.id));
  return items;
}

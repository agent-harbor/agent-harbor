// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The session viewers that show each status row widget (protocol 1.4,
 * `specs/Plugin-Framework.md` § Per-viewer slot content).
 *
 * A session viewer that shows a contributed widget sends
 * `contribution/open { contributionId, surface: "tui", viewer, session, view, box }`
 * for the widget's slot when it starts showing it and again whenever the
 * viewed session or the view changes, and `contribution/close
 * { contributionId, viewer }` when it stops. The server forwards both, tagged
 * with the viewer's tenant, and replays the open ones to a new host generation
 * after its handshake. The host keeps the open ones per tenant, widget and
 * viewer, delivers each to the plugin's tenant-tier worker as a
 * `contribution/event` of `type: "open"` (`value: { viewer, session, view }`)
 * or `"close"` (`value: { viewer }`), replays the kept ones to a worker once it
 * has activated, and relays a `slot/upsert` addressed to a viewer only while
 * that viewer has the widget open.
 *
 * Pure bookkeeping, like {@link BoxMemory}: no I/O, no worker handles.
 */

import type { ContributionEvent, SlotViewerOpen } from './plugin-api.js';
import { pluginOfContribution } from './box-memory.js';

/** The views a widget is opened in, as the per-view template keys name them. */
export const SLOT_VIEWS: readonly SlotViewerOpen['view'][] = [
  'native-live',
  'post-record',
  'activity',
];

/** A viewer id: 1 to 64 characters of `A-Z a-z 0-9 - _` (the viewer draws 128 random bits). */
const VIEWER_ID = /^[A-Za-z0-9_-]{1,64}$/;

/** The longest session id an open may name, in UTF-8 bytes. */
export const MAX_SESSION_ID_BYTES = 256;

/** The longest contribution id an open or close may name, in UTF-8 bytes. */
export const MAX_CONTRIBUTION_ID_BYTES = 256;

/**
 * The most open widgets the host keeps (the server keeps as many). An open for
 * a new `(tenant, widget, viewer)` beyond it evicts the least recently opened
 * one, so made-up viewer ids cannot grow the memory without bound.
 */
export const MAX_KEPT_OPENS = 1024;

/** One viewer's open widget. */
export interface ViewerOpen extends SlotViewerOpen {
  tenant: string;
  contributionId: string;
}

/** Whether `value` is a viewer id of the shape the protocol allows. */
export function isViewerId(value: unknown): value is string {
  return typeof value === 'string' && VIEWER_ID.test(value);
}

/** Whether `value` is a contribution id of an allowed length. */
function isContributionId(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length > 0 &&
    Buffer.byteLength(value, 'utf8') <= MAX_CONTRIBUTION_ID_BYTES
  );
}

/**
 * Read a `contribution/open` of a status row widget for `tenant`: its
 * contribution id, viewer id, session id (non-empty, bounded) and view.
 * Anything else is not a viewer's open (`undefined`).
 */
export function parseViewerOpen(
  tenant: string,
  params: Record<string, unknown> | undefined,
): ViewerOpen | undefined {
  if (!params) return undefined;
  const { contributionId, viewer, session, view } = params;
  if (!isContributionId(contributionId) || !isViewerId(viewer)) return undefined;
  if (
    typeof session !== 'string' ||
    session.length === 0 ||
    Buffer.byteLength(session, 'utf8') > MAX_SESSION_ID_BYTES
  ) {
    return undefined;
  }
  if (typeof view !== 'string' || !(SLOT_VIEWS as readonly string[]).includes(view)) {
    return undefined;
  }
  return {
    tenant,
    contributionId,
    viewer,
    session,
    view: view as SlotViewerOpen['view'],
  };
}

/**
 * Read a `contribution/close` of one viewer: its contribution id and viewer
 * id, or `undefined` (a close without a viewer is not a viewer's close).
 */
export function parseViewerClose(
  params: Record<string, unknown> | undefined,
): { contributionId: string; viewer: string } | undefined {
  if (!params) return undefined;
  const { contributionId, viewer } = params;
  if (!isContributionId(contributionId) || !isViewerId(viewer)) return undefined;
  return { contributionId, viewer };
}

/** The `contribution/event` that tells a plugin's worker a viewer opened its widget. */
export function openEvent(open: ViewerOpen): ContributionEvent {
  return {
    contributionId: open.contributionId,
    surface: 'tui',
    type: 'open',
    value: { viewer: open.viewer, session: open.session, view: open.view },
  };
}

/** The `contribution/event` that tells a plugin's worker a viewer closed its widget. */
export function closeEvent(contributionId: string, viewer: string): ContributionEvent {
  return { contributionId, surface: 'tui', type: 'close', value: { viewer } };
}

/** The open widgets per `(tenant, widget, viewer)`, at most {@link MAX_KEPT_OPENS}. */
export class ViewerOpens {
  /** In open order, least recent first (a re-open moves an entry last). */
  private readonly opens = new Map<string, ViewerOpen>();

  constructor(private readonly limit: number = MAX_KEPT_OPENS) {}

  private static key(tenant: string, contributionId: string, viewer: string): string {
    return `${tenant}\u0000${contributionId}\u0000${viewer}`;
  }

  /** How many open widgets are kept. */
  get size(): number {
    return this.opens.size;
  }

  /**
   * Keep `open`, replacing the viewer's earlier open of the widget. Returns
   * whether what the plugin is told changed (a new viewer, or another session
   * or view), so an unchanged re-send is not delivered twice.
   */
  open(open: ViewerOpen): boolean {
    const key = ViewerOpens.key(open.tenant, open.contributionId, open.viewer);
    const before = this.opens.get(key);
    this.opens.delete(key);
    if (this.opens.size >= this.limit) {
      const oldest = this.opens.keys().next();
      if (!oldest.done) this.opens.delete(oldest.value);
    }
    this.opens.set(key, { ...open });
    return !before || before.session !== open.session || before.view !== open.view;
  }

  /** Forget a viewer's open widget. Returns whether it was open. */
  close(tenant: string, contributionId: string, viewer: string): boolean {
    return this.opens.delete(ViewerOpens.key(tenant, contributionId, viewer));
  }

  /** Whether `viewer` of `tenant` has the widget `contributionId` open. */
  isOpen(tenant: string, contributionId: string, viewer: string): boolean {
    return this.opens.has(ViewerOpens.key(tenant, contributionId, viewer));
  }

  /** The kept opens of `pluginId`'s widgets for `tenant`: what its worker is told after `activate`. */
  forWorker(pluginId: string, tenant: string): ViewerOpen[] {
    return [...this.opens.values()].filter(
      o => o.tenant === tenant && pluginOfContribution(o.contributionId) === pluginId,
    );
  }
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's right column (specs/WebUI-PRD.md, WHOME-AREQ6): ux-changes'
 * changes sidebar (specs/Task-Details-Review-Sidebar.md RS-AREQ9..RS-AREQ15) in
 * the Manager-conversation scope, its links opening the home page's own
 * conversations and the task pages.
 *
 * Its data comes from the server where the server has the routes: the AREQ
 * ledger (`GET /api/v1/areqs`, ux-ledger), the branch changes
 * (`GET /api/v1/manager/changes`, ux-changes) and the Manager's conversations
 * (`GET /api/v1/manager/conversations`, where a range comment is sent) are
 * probed once each; a group whose route answers uses ux-changes' REST client,
 * the other its mock, and
 * `mocked()` names what is mock for the page's banner. `?mock=1|0` in the URL
 * still forces one or the other (ux-changes' switch).
 */

import { createSignal, type Component } from 'solid-js';

import { ChangesSidebar } from '../../components/changes-sidebar/ChangesSidebar';
import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import { resolveChangesApi } from '../../components/changes-sidebar/changes-client';
import { conversationPath } from './config';
import type { ChangesSidebarScope } from './services';

// A filter that matches little: the probe asks whether the route exists, not for the ledger.
const AREQ_PROBE_QUERY = '?stage=withdrawn';
const AREQ_PROBE = '/api/v1/areqs';
const CHANGES_PROBE = '/api/v1/manager/changes';
const CONVERSATIONS_PROBE = '/api/v1/manager/conversations';
const AREQS_LABEL = 'AREQs';
const CHANGES_LABEL = 'changes (branches, needs you)';
const COMMENTS_LABEL = 'comments to the Manager';

export type ProbedChangesApi = ChangesApi & { mocked: () => string[] };

/** The answers that mean the server does not have a route (as the home API reads them). */
const MISSING_ROUTE = new Set([404, 405, 501]);

/**
 * Whether the server has the route at `path`. Only a missing-route answer
 * says no: an error, a 401 or a network failure says yes, so the sidebar's
 * REST client shows that error and retries, instead of the mock's
 * real-looking AREQs taking its place for the rest of the tab.
 */
export async function routeIsPresent(
  path: string,
  fetchImpl: (input: string) => Promise<Response>,
): Promise<boolean> {
  try {
    const res = await fetchImpl(path);
    void res.body?.cancel();
    return !MISSING_ROUTE.has(res.status);
  } catch {
    return true;
  }
}

/** A changes client that uses `http` for each group of routes the server has, `mock()` otherwise. */
export function createProbedChangesApi(opts: {
  http: ChangesApi;
  /** Built only if a group needs it. */
  mock: () => ChangesApi;
  probe: (path: string) => Promise<boolean>;
}): ProbedChangesApi {
  const [mocked, setMocked] = createSignal<string[]>([]);
  let mock: ChangesApi | undefined;
  const choose = (path: string, label: string) =>
    opts.probe(path).then(
      present => {
        if (present) return opts.http;
        setMocked(m => [...m, label].sort());
        return (mock ??= opts.mock());
      },
      // A probe that could not run says nothing about the route: stay on the server.
      () => opts.http,
    );
  const areqs = choose(AREQ_PROBE, AREQS_LABEL);
  const changes = choose(CHANGES_PROBE, CHANGES_LABEL);
  const conversations = choose(CONVERSATIONS_PROBE, COMMENTS_LABEL);
  return {
    mocked,
    listAreqs: () => areqs.then(a => a.listAreqs()),
    approveAreq: (key, reworded) => areqs.then(a => a.approveAreq(key, reworded)),
    rejectAreq: (key, reason) => areqs.then(a => a.rejectAreq(key, reason)),
    rewordAreq: (key, patch) => areqs.then(a => a.rewordAreq(key, patch)),
    managerChanges: conversationId => changes.then(a => a.managerChanges(conversationId)),
    sessionChanges: sessionId => changes.then(a => a.sessionChanges(sessionId)),
    needsYou: scope => changes.then(a => a.needsYou(scope)),
    // A comment on a range (an AREQ's or a diff's) goes to the server's
    // conversations whenever the server has them, whatever the ledger is.
    sendToManager: input => conversations.then(a => a.sendToManager!(input)),
  };
}

/** One changes client per browser tab, like the home API; the server builds one per render. */
let sharedApi: ProbedChangesApi | undefined;

function changesApi(fetchImpl: (input: string) => Promise<Response>): ProbedChangesApi {
  if (sharedApi) return sharedApi;
  const search = typeof window !== 'undefined' ? window.location.search : '';
  const forced = new URLSearchParams(search).get('mock');
  const probe = async (path: string) => {
    if (forced === '1' || forced === 'true') return false;
    if (forced === '0' || forced === 'false') return true;
    // On the server nothing is probed and nothing is called mock: the sidebar
    // reads only in the browser, and the banner then starts the same on both.
    if (typeof window === 'undefined') return true;
    return routeIsPresent(path === AREQ_PROBE ? `${path}${AREQ_PROBE_QUERY}` : path, fetchImpl);
  };
  const api = createProbedChangesApi({
    http: resolveChangesApi('?mock=0'),
    mock: () => resolveChangesApi('?mock=1'),
    probe,
  });
  if (typeof window !== 'undefined') sharedApi = api;
  return api;
}

export interface ChangesSidebarSlot {
  component: Component<{ scope: ChangesSidebarScope }>;
  /** What the sidebar shows from ux-changes' mock, for the page's banner. */
  mocked: () => string[];
}

export function createChangesSidebarSlot(
  navigate: (path: string) => void,
  fetchImpl: (input: string) => Promise<Response>,
): ChangesSidebarSlot {
  const api = changesApi(fetchImpl);
  return {
    mocked: api.mocked,
    component: props => (
      <ChangesSidebar
        api={api}
        scope={props.scope}
        onOpenConversation={id => navigate(conversationPath(id))}
        onOpenSession={id => navigate(`/tasks/${encodeURIComponent(id)}`)}
        class="min-h-0 flex-1"
      />
    ),
  };
}

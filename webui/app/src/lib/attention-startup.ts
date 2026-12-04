/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Starts the client attention reporter once, at app start
 * (specs/UI-Introspection-and-Steering-Broker.md § Client Attention Reports;
 * Notification-Routing A.10a). The app shell calls {@link startAppAttentionReporter}
 * from its root `onMount`; nothing else in the shell changes.
 *
 * - Browser only: it does nothing during SSR, and nothing under Vitest, so a
 *   unit test that renders the app root starts no timers and sends nothing.
 *   Storybook renders components, never the app root, so it never runs there.
 * - Not when signed out: the session check (`GET /api/v1/auth/webui/session`)
 *   answering 401 means nobody is signed in, and the reporter does not start.
 *   An `unknown` answer (a daemon that serves no web sign-in, the single-user
 *   case these reports exist for) starts it.
 * - Its transport is plain same-origin `fetch`, not the app's `apiClient`:
 *   that client's transport sends the viewer to sign-in on any 401, and a
 *   background report must never navigate. A report answered 401 (the session
 *   ended) stops the reporter instead.
 */

import {
  type AttentionReport,
  type AttentionReporter,
  type AttentionTransport,
  startAttentionReporter,
} from './attention-reporter';
import { fetchWebSession, type WebSessionStatus } from './webui-session';

/** The route a client's report is put to and deleted from. */
export function attentionRoute(clientId: string): string {
  return `/api/v1/ui/clients/${encodeURIComponent(clientId)}`;
}

/** Thrown by the transport when the hub says the session has ended. */
export class AttentionUnauthorized extends Error {
  constructor() {
    super('the hub refused the attention report: not signed in');
    this.name = 'AttentionUnauthorized';
  }
}

/**
 * The reporter's transport over same-origin `fetch`. `onUnauthorized` runs
 * once when a report is answered 401.
 */
export function fetchAttentionTransport(
  fetchImpl: typeof fetch,
  onUnauthorized: () => void,
): AttentionTransport {
  return {
    async put(clientId: string, report: AttentionReport) {
      const response = await fetchImpl(attentionRoute(clientId), {
        method: 'PUT',
        credentials: 'same-origin',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(report),
      });
      if (response.status === 401) {
        onUnauthorized();
        throw new AttentionUnauthorized();
      }
    },
    async remove(clientId: string) {
      // `keepalive` lets the DELETE outlive the page it is sent from
      // (https://fetch.spec.whatwg.org/#request-keepalive-flag).
      await fetchImpl(attentionRoute(clientId), {
        method: 'DELETE',
        credentials: 'same-origin',
        keepalive: true,
      });
    },
  };
}

export interface AppAttentionEnvironment {
  /** False during SSR. */
  browser: boolean;
  /** True under Vitest. */
  test: boolean;
  fetchImpl: typeof fetch;
  session: () => Promise<WebSessionStatus>;
  start: typeof startAttentionReporter;
}

function defaultEnvironment(): AppAttentionEnvironment {
  return {
    browser: typeof window !== 'undefined' && typeof document !== 'undefined',
    test: import.meta.env?.MODE === 'test' || Boolean(import.meta.env?.['VITEST']),
    fetchImpl: (...args) => fetch(...args),
    session: fetchWebSession,
    start: startAttentionReporter,
  };
}

let running: Promise<AttentionReporter | undefined> | undefined;

/**
 * Start the reporter for this tab, once. Resolves to the reporter, or
 * `undefined` when it did not start (SSR, a test, or nobody signed in).
 */
export function startAppAttentionReporter(
  env: AppAttentionEnvironment = defaultEnvironment(),
): Promise<AttentionReporter | undefined> {
  if (!env.browser || env.test) return Promise.resolve(undefined);
  running ??= (async () => {
    const status = await env.session().catch((): WebSessionStatus => ({ kind: 'unknown' }));
    if (status.kind === 'signed-out') return undefined;
    // The transport stops the reporter it serves, which exists only once
    // `start` returns; the holder lets the callback reach it.
    const holder: { reporter?: AttentionReporter } = {};
    const transport = fetchAttentionTransport(env.fetchImpl, () => holder.reporter?.stop());
    holder.reporter = env.start(transport);
    return holder.reporter;
  })();
  return running;
}

/** For tests: forget the running reporter so another can start. */
export function resetAppAttentionReporterForTests(): void {
  running = undefined;
}

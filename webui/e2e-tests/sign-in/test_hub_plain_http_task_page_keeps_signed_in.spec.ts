/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A signed-in operator on a task page of a hub served over plain HTTP.
 *
 * The regression (2026-11-14, the macbook-2012 hub after pin 21): the hub's
 * WebUI asked for the password on every task page. The hub is reached as
 * `http://<name>:39030`, which is not a potentially trustworthy origin, so the
 * browser sends no `Sec-Fetch-Site` header
 * (<https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header>, sent only to
 * potentially trustworthy URLs). The hub then refused the sign-in cookie on
 * every change (specs/Self-Hosted-Fleet.md § 3.9), the task page's viewing
 * heartbeat (`PUT /api/v1/sessions/{id}/viewing`) answered 401 although the
 * session was live, and the WebUI took that 401 for "signed out".
 *
 * Two tests, one walk:
 *
 * - `test_hub_plain_http_task_page_keeps_signed_in`: a change the hub refuses
 *   while the session is live leaves the page in place (WSIGN-AREQ1 sends
 *   only a *signed-out* visit to sign-in, specs/WebUI-PRD.md). The heartbeat's
 *   `Origin` is rewritten to a foreign one, which the hub refuses by design
 *   (§ 3.9, "Plain-HTTP fallback"), so the 401 is the hub's own.
 * - `test_hub_plain_http_heartbeat_is_admitted_from_its_own_origin`: the
 *   heartbeat as the browser sends it, with no Fetch Metadata and the hub's own
 *   `Origin`, is admitted (the operator's decision of 2026-11-14, "Both:
 *   Origin now, HTTPS next").
 *
 * Real: the `ah server start` hub of each test (`./sign-in-hub.ts`, isolated
 * `AH_HOME`, REST authentication on, its password set by `ah server
 * set-password`), its session registered over its real direct-session API, the
 * password sign-in, the heartbeat's request and the hub's answer, and the
 * browser's own decision not to send Fetch Metadata. The browser reaches the
 * hub as `http://hub.test:<port>`: Chromium maps that name to 127.0.0.1
 * (`--host-resolver-rules` in `./playwright.config.ts`), which keeps the origin
 * as untrustworthy as the LAN hub's, where `127.0.0.1` itself would be
 * trustworthy and hide the bug.
 *
 * One stub, justified: `GET /api/v1/inbox` is answered with one waiting item
 * for the registered session. A real waiting item needs a live agent that parks
 * for input, which this hub (its agent is `/bin/echo`) cannot run; what is
 * under test is the heartbeat that item starts and the WebUI's reaction to the
 * hub's answer, and the heartbeat itself goes to the real hub.
 */

import { randomUUID } from 'node:crypto';

import { expect, test, type Browser } from '@playwright/test';

import { TestLog, removeRoot, tempRoot } from '../shf-m14/fleet-harness';
import { HUB_PASSWORD, startSignInHub } from './sign-in-hub';
import { UNTRUSTWORTHY_HUB_NAME } from './untrustworthy-origin';

/** How long the page must stay put after the heartbeat's answer. */
const SETTLE_MS = 5_000;

/** An origin that is not the hub's: the hub refuses a change from it. */
const FOREIGN_ORIGIN = 'http://elsewhere.test';

interface Heartbeat {
  status: number;
  secFetchSite: string | null;
}

interface Walk {
  heartbeats: Heartbeat[];
  /** Session checks the page made after a refused heartbeat. */
  sessionChecksAfterRefusal: number;
  /** The path the page shows after settling. */
  finalPath: string;
  target: string;
  /** `GET /api/v1/auth/webui/session` from the page, after settling. */
  sessionStatus: number;
}

/**
 * Start a hub, register a session, sign in through the WebUI at the
 * untrustworthy origin, open the session's task page and let its heartbeat
 * run. `foreignOrigin` rewrites the heartbeat's `Origin`, so the hub refuses
 * it as it refuses a change from another page.
 */
async function walkTaskPage(browser: Browser, name: string, foreignOrigin: boolean): Promise<Walk> {
  const log = new TestLog(name, 'sign-in');
  const root = tempRoot('plain-http-task');
  let stop: () => Promise<void> = async () => undefined;
  try {
    const hub = await startSignInHub(root, log);
    stop = () => hub.proc.stop();
    const port = new URL(hub.restBase).port;
    const base = `http://${UNTRUSTWORTHY_HUB_NAME}:${port}`;

    // A session on the hub, registered the way a machine's daemon registers
    // one it runs (`PUT /api/v1/sessions/{id}/direct`).
    const sessionId = randomUUID();
    const registered = await fetch(`${hub.restBase}/api/v1/sessions/${sessionId}/direct`, {
      method: 'PUT',
      headers: {
        Authorization: `ApiKey ${hub.apiKey}`,
        'Content-Type': 'application/json',
        'X-AH-Device-Id': 'plain-http-e2e-device',
      },
      body: JSON.stringify({ agent: 'claude', status: 'running', host: 'e2e-host' }),
    });
    expect(registered.status, 'registering the direct session').toBeLessThan(300);

    const context = await browser.newContext();
    try {
      const page = await context.newPage();
      page.on('pageerror', error => log.record(`pageerror: ${String(error)}`));
      await page.route('**/api/v1/inbox*', route =>
        route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            generatedAt: new Date().toISOString(),
            items: [
              {
                id: `item-${sessionId}`,
                kind: 'ended_turn',
                session: { id: sessionId, agent: 'claude', status: 'running' },
                priority: 'normal',
                effectivePriority: 'normal',
                position: 1,
                explanation: 'waiting for you',
                enteredAt: new Date(Date.now() - 60_000).toISOString(),
              },
            ],
          }),
        }),
      );
      const heartbeatPath = `/api/v1/sessions/${sessionId}/viewing`;
      if (foreignOrigin) {
        await page.route(`**${heartbeatPath}`, route =>
          route.continue({ headers: { ...route.request().headers(), origin: FOREIGN_ORIGIN } }),
        );
      }

      // Every heartbeat, the hub's answer to it and the header that decides
      // it; and every session check after a refused one.
      const heartbeats: Heartbeat[] = [];
      let sessionChecksAfterRefusal = 0;
      page.on('response', response => {
        const request = response.request();
        const path = new URL(request.url()).pathname;
        if (
          heartbeats.some(beat => beat.status === 401) &&
          request.method() === 'GET' &&
          path === '/api/v1/auth/webui/session'
        ) {
          sessionChecksAfterRefusal += 1;
        }
        if (request.method() === 'PUT' && path === heartbeatPath) {
          void request.allHeaders().then(headers => {
            heartbeats.push({
              status: response.status(),
              secFetchSite: headers['sec-fetch-site'] ?? null,
            });
          });
        }
      });

      // Sign in with the password, as the operator does.
      const target = `/tasks/${sessionId}`;
      await page.goto(`${base}${target}`, { waitUntil: 'domcontentloaded' });
      await expect(page).toHaveURL(/\/auth\/password(\?|$)/);
      await page.locator('#webui-password').fill(HUB_PASSWORD);
      await page.getByRole('button', { name: 'Sign in' }).click();
      await page.waitForURL(url => url.pathname === target, { timeout: 60_000 });
      log.record(`signed in and on ${target}`);

      // The task page shows the waiting item, which starts the heartbeat.
      await expect
        .poll(() => heartbeats.length, { message: 'the viewing heartbeat is sent' })
        .toBeGreaterThan(0);
      log.record(`heartbeat: ${JSON.stringify(heartbeats[0])}`);
      if (heartbeats[0]!.status === 401) {
        await expect
          .poll(() => sessionChecksAfterRefusal, {
            message: 'the 401 is checked against the session',
          })
          .toBeGreaterThan(0);
      }
      await page.waitForTimeout(SETTLE_MS);
      const sessionStatus = await page.evaluate(
        async () => (await fetch('/api/v1/auth/webui/session')).status,
      );
      const walk = {
        heartbeats,
        sessionChecksAfterRefusal,
        finalPath: new URL(page.url()).pathname,
        target,
        sessionStatus,
      };
      log.record(`walk: ${JSON.stringify({ ...walk, heartbeats: heartbeats.slice(0, 3) })}`);
      return walk;
    } finally {
      await context.close();
    }
  } catch (error) {
    log.record(`failed: ${String(error)}`);
    console.error(`plain-HTTP task page test failed; ${log.context()}`);
    throw error;
  } finally {
    await stop();
    removeRoot(root);
  }
}

test('test_hub_plain_http_task_page_keeps_signed_in', async ({ browser }) => {
  const walk = await walkTaskPage(browser, 'test_hub_plain_http_task_page_keeps_signed_in', true);

  expect(
    walk.heartbeats[0]!.secFetchSite,
    'a plain-HTTP origin sends no Fetch Metadata',
  ).toBeNull();
  expect(walk.heartbeats[0]!.status, 'the hub refuses a change from another origin').toBe(401);
  expect(
    walk.sessionChecksAfterRefusal,
    'the page asked whether its session is live',
  ).toBeGreaterThan(0);
  // The operator is still signed in, so the page stays where it is.
  expect(walk.finalPath, 'the task page is not replaced by sign-in').toBe(walk.target);
  expect(walk.sessionStatus, 'the web session is still live').toBe(200);
});

test('test_hub_plain_http_heartbeat_is_admitted_from_its_own_origin', async ({ browser }) => {
  const walk = await walkTaskPage(
    browser,
    'test_hub_plain_http_heartbeat_is_admitted_from_its_own_origin',
    false,
  );

  expect(
    walk.heartbeats[0]!.secFetchSite,
    'a plain-HTTP origin sends no Fetch Metadata',
  ).toBeNull();
  expect(
    walk.heartbeats.map(beat => beat.status),
    'the hub admits the heartbeat from its own origin over plain HTTP',
  ).not.toContain(401);
  expect(walk.heartbeats[0]!.status).toBe(204);
  expect(walk.finalPath, 'the task page stays').toBe(walk.target);
});

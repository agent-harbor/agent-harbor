/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `test_hub_plain_http_task_page_keeps_signed_in` — a signed-in operator who
 * opens a task page on a hub served over plain HTTP stays on that page.
 *
 * The regression (2026-11-14, the macbook-2012 hub after pin 21): the hub's
 * WebUI asked for the password on every task page. The hub is reached as
 * `http://<name>:39030`, which is not a potentially trustworthy origin, so the
 * browser sends no `Sec-Fetch-Site` header
 * (<https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header>, sent only to
 * potentially trustworthy URLs). The hub admits the sign-in cookie on a request
 * that is not GET or HEAD only with `Sec-Fetch-Site: same-origin`
 * (specs/Self-Hosted-Fleet.md § 3.9), so the task page's viewing heartbeat
 * (`PUT /api/v1/sessions/{id}/viewing`, specs/Manager-Agent.md "What holds an
 * item: viewer heartbeats") answers 401 although the session is live, and the
 * WebUI took every 401 for "signed out" and replaced the page with the
 * password form. Signing in again could not help: the next heartbeat did the
 * same. The page must keep a live session in place (WSIGN-AREQ1 sends a
 * *signed-out* visit to sign-in, specs/WebUI-PRD.md).
 *
 * Real: the `ah server start` hub of this test (`./sign-in-hub.ts`, isolated
 * `AH_HOME`, REST authentication on, its password set by `ah server
 * set-password`), its session registered over its real direct-session API, the
 * password sign-in, the heartbeat's request and the hub's real 401 for it, and
 * the browser's own decision not to send Fetch Metadata. The browser reaches
 * the hub as `http://hub.test:<port>`: Chromium maps that name to 127.0.0.1
 * (`--host-resolver-rules` in `./playwright.config.ts`), which keeps the origin
 * as untrustworthy as the LAN hub's, where `127.0.0.1` itself would be
 * trustworthy and hide the bug.
 *
 * One stub, justified: `GET /api/v1/inbox` is answered with one waiting item
 * for the registered session. A real waiting item needs a live agent that parks
 * for input, which this hub (its agent is `/bin/echo`) cannot run; what is
 * under test is the WebUI's reaction to the heartbeat that item starts, and the
 * heartbeat itself goes to the real hub.
 */

import { randomUUID } from 'node:crypto';

import { expect, test } from '@playwright/test';

import { TestLog, removeRoot, tempRoot } from '../shf-m14/fleet-harness';
import { HUB_PASSWORD, startSignInHub } from './sign-in-hub';
import { UNTRUSTWORTHY_HUB_NAME } from './untrustworthy-origin';

/** How long the page must stay put after the refused heartbeat. */
const SETTLE_MS = 5_000;

test('test_hub_plain_http_task_page_keeps_signed_in', async ({ browser }) => {
  const log = new TestLog('test_hub_plain_http_task_page_keeps_signed_in', 'sign-in');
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

      // Every heartbeat and the hub's answer to it, with the header that
      // decides it.
      const heartbeats: Array<{ status: number; secFetchSite: string | null }> = [];
      // Each time the page asks the hub whether its session is live, after
      // the first refused heartbeat: the check the fix makes before navigating.
      let sessionChecksAfterRefusal = 0;
      page.on('response', response => {
        const request = response.request();
        if (
          heartbeats.some(beat => beat.status === 401) &&
          request.method() === 'GET' &&
          new URL(request.url()).pathname === '/api/v1/auth/webui/session'
        ) {
          sessionChecksAfterRefusal += 1;
        }
        if (
          request.method() === 'PUT' &&
          request.url().endsWith(`/sessions/${sessionId}/viewing`)
        ) {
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

      // The task page shows the waiting item, which starts the heartbeat; the
      // hub refuses it, because this origin carries no Fetch Metadata.
      await expect
        .poll(() => heartbeats.length, { message: 'the viewing heartbeat is sent' })
        .toBeGreaterThan(0);
      log.record(`heartbeat: ${JSON.stringify(heartbeats[0])}`);
      expect(heartbeats[0]!.secFetchSite, 'a plain-HTTP origin sends no Fetch Metadata').toBeNull();
      expect(heartbeats[0]!.status, 'the hub refuses the cookie on the heartbeat').toBe(401);

      // The page asked the hub and kept its place because the session is live.
      await expect
        .poll(() => sessionChecksAfterRefusal, {
          message: 'the 401 is checked against the session',
        })
        .toBeGreaterThan(0);

      // The operator is still signed in, so the page stays where it is.
      await page.waitForTimeout(SETTLE_MS);
      expect(new URL(page.url()).pathname, 'the task page is not replaced by sign-in').toBe(target);
      const session = await page.evaluate(async () => {
        const response = await fetch('/api/v1/auth/webui/session');
        return response.status;
      });
      expect(session, 'the web session is still live').toBe(200);
      log.record('passed: the refused heartbeat left the signed-in task page in place');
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
});

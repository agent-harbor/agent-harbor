/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `vcp_1d_call_survives_navigation` (milestones/2026-11-27-Voice-Calls-In-
 * Product.milestones.org, VCP-M1d; specs/WebUI-PRD.md WCALL-AREQ4: "The call
 * belongs to the app shell, not to the page. Moving to another page of the
 * app keeps it").
 *
 * Everything is real: the voice prototypes' conductor as the call engine with
 * its fake talker (`conductor.ts`), an `ah server start` hub pointed at it and
 * serving the CSR WebUI (`../shf-m14/fleet-harness.ts`), signed in with the
 * hub's password. A call request published to the hub rings in the page; the
 * page answers it, collapses the panel into the call bar, and moves to three
 * other pages of the app. On each, the call bar is still in the shell's bottom
 * band and the page's microphone frames still go up the call's media socket.
 * Hang up then ends the call as the user's.
 *
 * Mocks, and why: none in the product. The microphone is Chromium's fake
 * capture device (playwright.config.ts), because an automated run must never
 * open a real one; the frames it makes are real frames on the real socket.
 * The moves between pages are the router's own client-side navigation,
 * started with the History API (a full page load would end the call, as the
 * spec says a reload does).
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test, type Page, type WebSocket } from '@playwright/test';

import { ENGINE_TOKEN, startConductor } from './conductor';
import {
  TestLog,
  ensure,
  removeRoot,
  runAh,
  startHub,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

/** A test password; it guards a hub that lives only for this test. */
const PASSWORD = 'webui-calls-test-password';
const TITLE = 'The fes-m13 landing failed twice';
/** The pages the call follows the user through, after the dashboard. */
const PAGES = ['/settings', '/inbox', '/notes'];

/** Moves the app to `to` the way its own links do: a client-side route change. */
async function navigateInApp(page: Page, to: string): Promise<void> {
  await page.evaluate(target => {
    window.history.pushState({}, '', target);
    window.dispatchEvent(new PopStateEvent('popstate', { state: {} }));
  }, to);
  await expect(page).toHaveURL(new RegExp(`${to.replace('/', '\\/')}(\\?|$)`));
}

test('vcp_1d_call_survives_navigation', async ({ page }) => {
  const log = new TestLog('vcp_1d_call_survives_navigation', 'voice-calls');
  const root = tempRoot('webui-calls');
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(String(error));
    log.record(`pageerror: ${String(error)}`);
  });
  // The call's media socket, and the microphone frames the page sends up it.
  let framesSent = 0;
  let mediaSockets = 0;
  page.on('websocket', (socket: WebSocket) => {
    if (!/\/voice\/calls\/[^/]+\/media/.test(socket.url())) return;
    mediaSockets += 1;
    log.record(`media socket opened: ${socket.url()}`);
    socket.on('framesent', () => {
      framesSent += 1;
    });
    socket.on('close', () => log.record('media socket closed'));
  });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const conductor = await startConductor(root, log);
    procs.push(conductor.proc);
    const hub = await startHub(root, log, {
      AH_VOICE_ENGINE_URL: conductor.engineUrl,
      AH_VOICE_ENGINE_TOKEN: ENGINE_TOKEN,
    });
    procs.push(hub.proc);

    const passwordFile = path.join(root, 'webui-password.txt');
    fs.writeFileSync(passwordFile, `${PASSWORD}\n`, { mode: 0o600 });
    await runAh(
      'set-password',
      ['server', 'set-password', '--password-file', passwordFile],
      {
        AH_HOME: hub.home,
        HOME: hub.home,
        AH_DAEMON_DB_PATH: path.join(hub.home, 'daemon.sqlite'),
      },
      log,
    );

    await page.goto(`${hub.restBase}/auth/password`, { waitUntil: 'domcontentloaded' });
    await page.locator('#webui-password').fill(PASSWORD);
    await page.getByRole('button', { name: 'Sign in' }).click();
    // The sign-in page is hydrated already: wait for the sign-in itself, which
    // sets the session cookie and leaves the page, before opening another.
    await expect(page).not.toHaveURL(/\/auth\/password/, { timeout: 120_000 });
    await page.goto(`${hub.restBase}/dashboard`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });

    // The Manager asks for a call; the engine prepares it while it rings.
    const published = await fetch(`${hub.restBase}/api/v1/manager/call-requests`, {
      method: 'POST',
      headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        title: TITLE,
        situation: 'The same browser test failed on both landings.',
        questions: ['Retry once more, or hold the branch?'],
        brief: `# Call brief: ${TITLE}\n\nThe upload test failed on both landings.\n`,
        identifiers: ['fes-m13', 'upload_dialog.spec.ts'],
      }),
    });
    const publishedBody = await published.text();
    log.record(`POST /manager/call-requests: ${published.status} ${publishedBody}`);
    ensure(published.status === 201, 'the hub accepts the call request', log);
    await waitFor('the engine to prepare the call', 120_000, log, async () => {
      const rings = await hub.getJson('/api/v1/voice/rings');
      const ring = (rings.rings ?? rings.items ?? []).find(
        (r: { title?: string }) => r.title === TITLE,
      );
      return ring?.engineReady && ring?.openingReady ? ring : undefined;
    });

    // --- it rings in the page, and the page accepts --------------------
    // A call request's toast offers Accept (an urgent call's, Answer:
    // WCALL-AREQ1). The ring lasts 45 s, so it is accepted at once.
    const toast = page.getByTestId('call-ring-toast');
    await expect(toast).toContainText(TITLE);
    await toast.getByRole('button', { name: /^Accept/ }).click();
    await expect(page.getByTestId('active-call-panel')).toBeVisible();
    await waitFor('the microphone frames to go up', 60_000, log, async () =>
      framesSent > 20 ? framesSent : undefined,
    );
    ensure(mediaSockets === 1, 'one media socket for the call', log);

    // --- collapsed into the bar, the call follows the user --------------
    await page.getByTestId('call-collapse').click();
    for (const to of PAGES) {
      const before = framesSent;
      await navigateInApp(page, to);
      const bar = page.getByTestId('app-shell-band').getByTestId('call-bar');
      await expect(bar).toBeVisible();
      await expect(bar).toContainText(TITLE);
      await waitFor(`the frames to keep flowing on ${to}`, 30_000, log, async () =>
        framesSent > before + 20 ? framesSent : undefined,
      );
      log.record(`${to}: call bar shown, ${framesSent - before} frames sent`);
    }
    ensure(mediaSockets === 1, 'the same media socket on every page: no reconnect', log);

    // --- Hang up ends the call as the user's ----------------------------
    await page.getByTestId('call-bar').getByTestId('call-hang-up').click();
    await expect(page.getByTestId('call-ended')).toHaveText('You hung up.');
    expect(pageErrors).toEqual([]);
  } finally {
    for (const proc of procs.reverse()) await proc.stop();
    log.record(`log: ${log.path}`);
    removeRoot(root);
  }
});

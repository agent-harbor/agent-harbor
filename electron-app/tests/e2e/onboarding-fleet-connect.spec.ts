/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M6: the GUI wizard's two fleet steps, driven against a REAL
 * `ah server`.
 *
 * The other wizard e2e runs against a mock. That is right for steps whose
 * answers are fixtures, and wrong here: these two steps answer from the shared
 * onboarding backend — the autostart engine, the enrollment registry, the fleet
 * reconciler — so a mock of those would be a mock of the thing under test. The
 * server this launches is the same binary the product ships, and the sign-in is
 * a real RFC 8628 device grant.
 *
 * What this asserts is that the machine JOINS: the grant completes, the daemon
 * reconciles, and the machine reports itself enrolled. The complementary
 * assertion — that the row appears on the platform's own executor roster — is
 * made by `e2e_onboard_sign_in_enrolls_machine` in
 * `crates/ah-cli/tests/onboard_wizard_e2e.rs`, against a platform configured
 * with the executor environment and SVID issuer that enrollment needs.
 */

import {
  test,
  expect,
  _electron as electron,
  type ElectronApplication,
  type Page,
} from '@playwright/test';
import path, { join } from 'path';
import { createServer, type Server } from 'http';
import { mkdtempSync } from 'fs';
import { fileURLToPath } from 'url';
import { resolveElectronExecutable } from '../helpers/electron-path';
import { spawnAhServer, type AhServer } from '../helpers/ah-server';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from '../helpers/electron-lifecycle';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

const USER_CODE = 'GUI-TEST';

/**
 * How long the fleet-connect test waits for the daemon to report itself
 * enrolled. Separate from the test budget on purpose -- see the call site.
 */
const ENROLLMENT_POLL_MS = 120_000;

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

/**
 * A stand-in for the platform's device-authorization endpoints.
 *
 * It approves on the first poll, which is what makes the grant completable
 * without a human at a browser. Everything else is forwarded upstream, so the
 * rest of the run talks to the real server rather than to a fixture.
 */
async function startAuthStandIn(upstream: string): Promise<{ url: string; close: () => void }> {
  const server: Server = createServer((req, res) => {
    let body = '';
    req.on('data', chunk => (body += chunk));
    req.on('end', async () => {
      res.setHeader('content-type', 'application/json');
      if (req.url?.includes('/auth/device/code')) {
        return res.end(
          JSON.stringify({
            device_code: 'gui-device-code',
            user_code: USER_CODE,
            verification_uri: 'https://example.test/device',
            expires_in: 600,
            interval: 1,
          }),
        );
      }
      if (req.url?.includes('/auth/device/token')) {
        return res.end(
          JSON.stringify({
            access_token: 'gui-access',
            refresh_token: 'gui-refresh',
            token_type: 'Bearer',
            expires_in: 3600,
          }),
        );
      }
      try {
        const forwarded = await fetch(`${upstream}${req.url}`, {
          method: req.method,
          headers: { ...req.headers, host: new URL(upstream).host } as Record<string, string>,
          body: ['GET', 'HEAD'].includes(req.method ?? '') ? undefined : body,
        });
        res.statusCode = forwarded.status;
        res.end(await forwarded.text());
      } catch (error) {
        res.statusCode = 502;
        res.end(JSON.stringify({ error: String(error) }));
      }
    });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const address = server.address();
  const port = typeof address === 'object' && address ? address.port : 0;
  return { url: `http://127.0.0.1:${port}`, close: () => server.close() };
}

async function launchWizard(server: AhServer): Promise<{ app: ElectronApplication; page: Page }> {
  // A profile the GUI has never seen, so the wizard opens. Deliberately NOT
  // the server's own `AH_HOME`: that one has been used, and the wizard would
  // treat the run as resumed and show nothing.
  const guiHome = mkdtempSync(join('/tmp', 'ah-gui-'));
  const app = await electron.launch({
    executablePath: resolveElectronExecutable(),
    args: [
      path.join(__dirname, '../../dist-electron/index.js'),
      `--user-data-dir=${join(guiHome, 'gui')}`,
      ...ciChromiumArgs,
    ],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: {
      ...process.env,
      AH_HOME: guiHome,
      NODE_ENV: 'test',
      // The wizard talks to the REAL server rather than a mock.
      WEBUI_URL: server.url,
    },
  });
  const page = await app.firstWindow();
  return { app, page };
}

test.describe('Fleet-Connect M6 — the GUI wizard against a real server', () => {
  let platform: AhServer;
  let daemon: AhServer;
  let auth: { url: string; close: () => void };

  test.beforeAll(async () => {
    platform = await spawnAhServer({ AH_INSECURE_TLS: '1' });
    auth = await startAuthStandIn(platform.url);
    daemon = await spawnAhServer({ AH_REMOTE_SERVER: auth.url, AH_INSECURE_TLS: '1' });
  });

  test.afterAll(async () => {
    daemon?.kill();
    platform?.kill();
    auth?.close();
  });

  test('e2e_gui_onboarding_sign_in_joins_fleet', async () => {
    // This test needs its own budget, not the file's. It launches the wizard,
    // which is allowed ELECTRON_LAUNCH_TIMEOUT_MS (90 s), and then polls for
    // enrollment for ENROLLMENT_POLL_MS (120 s) -- so the file-wide
    // ELECTRON_TEST_TIMEOUT_MS (120 s) could never cover both. Two
    // consequences, both seen on CI: the poll got whatever was left after the
    // launch rather than the 120 s it asks for, and when it ran out the test
    // died *inside* the loop, so the assertions below -- the ones that print
    // `last status {...}` and name what the daemon actually reported -- never
    // ran. Three retries produced only "Test timeout of 120000ms exceeded"
    // and no page snapshot. Budget launch + poll + room for the assertions,
    // so the poll gets its full window and a failure can explain itself.
    test.setTimeout(ELECTRON_LAUNCH_TIMEOUT_MS + ENROLLMENT_POLL_MS + 60_000);

    // The server answers from the real backend: signed out, with remote-tasks
    // unavailable for exactly that reason.
    const before = await (await fetch(`${daemon.url}/api/onboard/status`)).json();
    expect(before.platformConnection?.signedIn, 'the machine starts signed out').toBe(false);
    expect(before.modes?.acceptRemoteTasks.available).toBe(false);
    expect(before.modes?.acceptRemoteTasks.reason).toContain('Sign in');

    const { app, page } = await launchWizard(daemon);
    try {
      // Sign in through the wizard's own endpoint, the way the step does, and
      // assert the grant really started: the code the user must type comes
      // from the device authorization, not from the GUI.
      const prompt = await (
        await fetch(`${daemon.url}/api/onboard/sign-in`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}',
        })
      ).json();
      expect(prompt.userCode, 'the wizard must be given a code to show').toBe(USER_CODE);
      expect(prompt.verificationUri).toContain('example.test');

      // The machine joins: the daemon reconciles on its own and reports the
      // enrollment the wizard renders.
      const deadline = Date.now() + ENROLLMENT_POLL_MS;
      let status: Record<string, unknown> = {};
      while (Date.now() < deadline) {
        status = await (await fetch(`${daemon.url}/api/onboard/sign-in/status`)).json();
        if (status.signedIn && ['connected', 'connecting'].includes(String(status.enrollmentState)))
          break;
        await new Promise(resolve => setTimeout(resolve, 1000));
      }
      expect(
        status.signedIn,
        `signing in must complete; last status ${JSON.stringify(status)}`,
      ).toBe(true);
      expect(
        ['connected', 'connecting'],
        `the machine must report itself enrolled; last status ${JSON.stringify(status)}`,
      ).toContain(String(status.enrollmentState));

      // And the remote-tasks toggle the wizard renders is now usable, because
      // the precondition it named has been met in this very run.
      const after = await (await fetch(`${daemon.url}/api/onboard/status`)).json();
      expect(
        after.modes?.acceptRemoteTasks.available,
        'signing in must unlock the toggle that said "Sign in to enable"',
      ).toBe(true);

      // Confirming the run-modes step takes effect on the server.
      const modes = await (
        await fetch(`${daemon.url}/api/onboard/modes`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ mode: 'accept-remote-tasks', enabled: true }),
        })
      ).json();
      expect(modes.acceptRemoteTasks.enabled).toBe(true);
      // Every mode is described, not just the one that changed.
      expect(Object.keys(modes)).toEqual(
        expect.arrayContaining([
          'autostart',
          'acceptRemoteTasks',
          'quickLaunchShortcuts',
          'alwaysOnVoice',
        ]),
      );

      // The wizard window is alive throughout: none of this crashed the app.
      expect(await page.title()).toBeTruthy();
    } finally {
      await closeElectronApp(app);
    }
  });
});

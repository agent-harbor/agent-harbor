/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account limits in the desktop app (`specs/Account-Limits-Dashboard.md`
 * § Electron app, milestone AL21): the application menu's "Account limits"
 * opens the dashboard, which shows the seeded accounts, and its data requests
 * carry the GUI token while a browser-automation window's request does not.
 *
 * Mock justification: the WebUI is served by the Electron tests' Node mock
 * server, whose account limits routes return fixed, invented accounts and
 * record each request's `Authorization` header
 * (`webui/mock-server/src/account-limits.ts`); the daemon's real handler and
 * its data-auth gate are covered by the Rust tests and the WebUI e2e suite.
 * `ah` is replaced by a two-line script that answers `ah webui --gui-token`
 * with an invented credential for the mock server's origin, because the real
 * command asks the real daemon for a real token. Everything else is the real
 * app: its main process, its menu, its token injection
 * (`daemon-ui-token.ts`) and the WebUI bundle.
 *
 * AL41 (§ Electron app, "On the hub view"): the main process's notifications
 * follow the daemon's stream, which relays the hub's fleet view. The mock
 * server's stream is scripted (`POST /__mock__/account-limits/events`) with
 * what the daemon's relay sends across a hub outage: a `view` event and a
 * fresh `snapshot` of the local copy, then the hub's again, and another
 * device's `window_updated`. The app's own feed, notifier, settings store and
 * `showNotification` run; only Electron's `Notification.show` is replaced in
 * the main process by a recorder, because a desktop notification is drawn by
 * the operating system, where a test cannot read it (and under Xvfb no
 * notification server may exist).
 *
 * Run with:
 *   yarn workspace agent-harbor-gui run test --project=electron tests/account-limits.spec.ts
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { chmod, mkdir, mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

import { resolveElectronExecutable } from './helpers/electron-path';
import { spawnMockServer, type MockServer } from './helpers/mock-server';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from './helpers/electron-lifecycle';

const __dirname = dirname(fileURLToPath(import.meta.url));

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

/** The invented GUI token the fake `ah` hands the app. Not a real credential. */
const FIXTURE_TOKEN = 'al21-invented-gui-token';
const EXPECTED_AUTHORIZATION = `AhUiToken ${FIXTURE_TOKEN}`;

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-zygote']
  : [];

interface RecordedRequest {
  method: string;
  path: string;
  authorization: string | null;
  probe: string | null;
}

async function recordedRequests(server: MockServer): Promise<RecordedRequest[]> {
  const response = await fetch(`${server.url}/__mock__/account-limits/requests`);
  const body = (await response.json()) as { requests: RecordedRequest[] };
  return body.requests;
}

/** Write a stand-in `ah` that answers `webui --gui-token` for `origin`. */
async function writeFakeAh(dir: string, origin: string): Promise<string> {
  const path = join(dir, 'ah');
  const credential = JSON.stringify({ url: `${origin}/`, token: FIXTURE_TOKEN });
  await writeFile(
    path,
    [
      '#!/bin/sh',
      '# AL21 Electron test fixture: an invented GUI credential for the mock server.',
      'case " $* " in',
      `  *" --gui-token "*) printf '%s\\n' '${credential}' ;;`,
      '  *) exit 2 ;;',
      'esac',
      '',
    ].join('\n'),
  );
  await chmod(path, 0o755);
  return path;
}

test.describe('Account limits menu entry', () => {
  // The stand-in `ah` is a POSIX shell script.
  test.skip(process.platform === 'win32', 'the fixture `ah` is a shell script');

  let server: MockServer | null = null;
  let app: ElectronApplication | undefined;
  let scratch: string | null = null;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    server?.kill();
    server = null;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  test('Account limits menu entry opens the dashboard with seeded windows', async () => {
    server = await spawnMockServer();
    scratch = await mkdtemp(join(tmpdir(), 'ah-al21-electron-'));
    const fakeAh = await writeFakeAh(scratch, server.url);

    app = await electron.launch({
      executablePath: resolveElectronExecutable(),
      args: [
        ...ciChromiumArgs,
        join(__dirname, '../dist-electron/index.js'),
        `--user-data-dir=${join(scratch, 'user-data')}`,
      ],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: server.url,
        AH_BINARY: fakeAh,
        AH_GUI_TOKEN_WITH_WEBUI_URL: '1',
      },
    });
    const page: Page = await app.firstWindow();
    await page.waitForSelector('#app', { timeout: 30_000 });

    // Open the dashboard the way the operator does: the application menu.
    await app.evaluate(({ Menu }) => {
      const item = Menu.getApplicationMenu()?.getMenuItemById('account-limits');
      if (!item) throw new Error('no "Account limits" item in the application menu');
      if (item.label !== 'Account limits') throw new Error(`menu item reads ${item.label}`);
      item.click();
    });

    await expect(page).toHaveURL(/\/portal\/account-limits$/, { timeout: 30_000 });
    const dashboard = page.getByTestId('account-limits-page');
    await expect(dashboard).toBeVisible({ timeout: 30_000 });
    await expect(dashboard.getByTestId('account-limits-sign-in-required')).toHaveCount(0);
    // Stable content only (account ids and percentages), so the assertions
    // hold whether the accounts are drawn as cards or as table rows.
    const work = dashboard.locator('[data-account-id="claude:al21-work"]');
    const side = dashboard.locator('[data-account-id="codex:al21-side"]');
    await expect(work).toBeVisible({ timeout: 30_000 });
    await expect(side).toBeVisible();
    await expect(work).toContainText(/73\s?%/);
    await expect(work).toContainText(/41\s?%/);
    await expect(side).toContainText(/100\s?%/);

    // The dashboard's own data requests (the list and its stream) carried
    // the GUI token.
    await expect
      .poll(
        async () =>
          (await recordedRequests(server!)).filter(
            request => request.probe === null && request.path === '/api/v1/account-limits/events',
          ).length,
        { timeout: 15_000 },
      )
      .toBeGreaterThan(0);
    const dashboardRequests = (await recordedRequests(server)).filter(
      request => request.probe === null,
    );
    expect(dashboardRequests.map(request => request.path)).toContain('/api/v1/account-limits');
    for (const request of dashboardRequests) {
      expect(request.authorization, request.path).toBe(EXPECTED_AUTHORIZATION);
    }

    // The same request from the GUI window and from a browser-automation
    // window: these share the app's default session (an automation profile
    // that is the app's own), so only the window tells them apart.
    const guiStatus = await page.evaluate(async name => {
      const response = await fetch('/api/v1/account-limits', {
        headers: { 'X-AH-Test-Probe': name },
      });
      return response.status;
    }, 'gui-window');
    expect(guiStatus).toBe(200);
    const automationStatus = await app.evaluate(
      async ({ BrowserWindow }, { origin, script }) => {
        const window = new BrowserWindow({ show: false });
        try {
          await window.loadURL(`${origin}/health`);
          return (await window.webContents.executeJavaScript(script)) as number;
        } finally {
          window.destroy();
        }
      },
      {
        origin: server.url,
        script:
          "fetch('/api/v1/account-limits', { headers: { 'X-AH-Test-Probe': 'automation-window' } })" +
          '.then(response => response.status)',
      },
    );
    expect(automationStatus).toBe(200);

    const probes = (await recordedRequests(server)).filter(request => request.probe !== null);
    const byProbe = (name: string) => probes.filter(request => request.probe === name);
    expect(byProbe('gui-window')).toHaveLength(1);
    expect(byProbe('gui-window')[0]?.authorization).toBe(EXPECTED_AUTHORIZATION);
    expect(byProbe('automation-window')).toHaveLength(1);
    expect(byProbe('automation-window')[0]?.authorization).toBeNull();
  });
});

/** The invented pinned account of the AL41 test. */
const PINNED_ACCOUNT = 'claude:al41-pinned';

/** Send one scripted event to every open account limits stream of `server`. */
async function scriptEvent(server: MockServer, event: string, data: unknown): Promise<number> {
  const response = await fetch(`${server.url}/__mock__/account-limits/events`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ event, data }),
  });
  expect(response.status, `scripting ${event}`).toBe(200);
  return ((await response.json()) as { delivered: number }).delivered;
}

/** An invented account as the stream describes it: availability and one 5-hour window. */
function pinnedAccount(available: boolean, usedPercent: number, deviceId: string): unknown {
  const now = Date.now();
  return {
    account_id: PINNED_ACCOUNT,
    agent: 'claude',
    name: 'al41-pinned',
    limit_provider: 'anthropic',
    plan_tier: null,
    signed_in: 'signed_in',
    availability: available
      ? { state: 'now', available_at_ms: null, reason: null, stale: false }
      : { state: 'at', available_at_ms: now + 3_600_000, reason: null, stale: false },
    windows: [fiveHourWindow(usedPercent, deviceId)],
    credentials: [],
    collectors: [],
    no_limit_source: false,
  };
}

function fiveHourWindow(usedPercent: number, deviceId: string): unknown {
  const now = Date.now();
  return {
    window_kind: 'rolling_5h',
    scope: '',
    label: null,
    used_percent: usedPercent,
    used: null,
    limit_value: null,
    unit: null,
    status: usedPercent >= 100 ? 'limited' : 'ok',
    reset_at_ms: now + 3_600_000,
    window_seconds: 18_000,
    observed_at_ms: now - 60_000,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: deviceId,
  };
}

test.describe('Account limits notifications on the hub view (AL41)', () => {
  test.skip(process.platform === 'win32', 'the fixture `ah` is a shell script');

  let server: MockServer | null = null;
  let app: ElectronApplication | undefined;
  let scratch: string | null = null;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    server?.kill();
    server = null;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  test('account limits notifications ignore an origin switch', async () => {
    server = await spawnMockServer();
    scratch = await mkdtemp(join(tmpdir(), 'ah-al41-electron-'));
    const fakeAh = await writeFakeAh(scratch, server.url);
    // The `gui` section of the app's settings store (electron-store's
    // `config.json` in the user-data directory): notifications on, one
    // account pinned, as the operator sets them.
    const userData = join(scratch, 'user-data');
    await mkdir(userData, { recursive: true });
    await writeFile(
      join(userData, 'config.json'),
      JSON.stringify({
        gui: { accountLimitsNotifications: true, pinnedAccounts: [PINNED_ACCOUNT] },
      }),
    );

    app = await electron.launch({
      executablePath: resolveElectronExecutable(),
      args: [
        ...ciChromiumArgs,
        join(__dirname, '../dist-electron/index.js'),
        `--user-data-dir=${userData}`,
      ],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: server.url,
        AH_BINARY: fakeAh,
        AH_GUI_TOKEN_WITH_WEBUI_URL: '1',
      },
    });
    // Record what the main process shows instead of drawing it (module docs).
    await app.evaluate(({ Notification }) => {
      const shown: Array<{ title: string; body: string }> = [];
      (globalThis as unknown as { __al41Shown: typeof shown }).__al41Shown = shown;
      try {
        Notification.isSupported = () => true;
      } catch {
        // Read-only on this build: the platform's own answer stands.
      }
      Notification.prototype.show = function show(this: Electron.Notification) {
        shown.push({ title: this.title, body: this.body });
      };
    });
    const shown = () =>
      app!.evaluate(
        () =>
          (globalThis as unknown as { __al41Shown: Array<{ title: string; body: string }> })
            .__al41Shown,
      );

    // The main process reads the stream with the GUI token once it holds it
    // (no renderer page opens it here). Wait until it is open.
    await expect
      .poll(
        async () =>
          (await recordedRequests(server!)).filter(
            request =>
              request.path === '/api/v1/account-limits/events' &&
              request.authorization === EXPECTED_AUTHORIZATION,
          ).length,
        { timeout: 60_000 },
      )
      .toBeGreaterThan(0);
    await expect
      .poll(() => scriptEvent(server!, 'sync_status', { state: 'local' }))
      .toBeGreaterThan(0);

    const hub = { origin: 'hub', hub: 'al41-hub-invented', as_of_ms: Date.now() };
    const fallback = {
      origin: 'local_fallback',
      hub: 'al41-hub-invented',
      as_of_ms: Date.now() - 600_000,
      hub_unreachable_since_ms: Date.now() - 60_000,
      reason: 'unreachable',
      scope: 'fleet',
    };
    const OWN = 'al41-workstation-invented';
    const EXECUTOR = 'al41-executor-invented';

    // The hub's view: the pinned account is limited.
    await scriptEvent(server, 'snapshot', {
      now_ms: Date.now(),
      accounts: [pinnedAccount(false, 50, EXECUTOR)],
      view: hub,
    });
    // The hub is lost: the local copy, which lags the hub, has it available.
    await scriptEvent(server, 'view', fallback);
    await scriptEvent(server, 'snapshot', {
      now_ms: Date.now(),
      accounts: [pinnedAccount(true, 50, OWN)],
      view: fallback,
    });
    // The hub is back, and says available too.
    await scriptEvent(server, 'view', hub);
    await scriptEvent(server, 'snapshot', {
      now_ms: Date.now(),
      accounts: [pinnedAccount(true, 50, EXECUTOR)],
      view: hub,
    });
    // Another device's reading crosses 90 %, then stays above it.
    for (const percent of [95, 97]) {
      await scriptEvent(server, 'window_updated', {
        account_id: PINNED_ACCOUNT,
        availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
        window: fiveHourWindow(percent, EXECUTOR),
        now_ms: Date.now(),
      });
    }
    // A last real transition marks the end: once it is shown, every event
    // before it has been decided.
    await scriptEvent(server, 'credentials_updated', {
      account_id: PINNED_ACCOUNT,
      signed_in: 'signed_in',
      plan_tier: null,
      availability: {
        state: 'at',
        available_at_ms: Date.now() + 60_000,
        reason: null,
        stale: false,
      },
      credentials: [],
      now_ms: Date.now(),
    });
    await scriptEvent(server, 'credentials_updated', {
      account_id: PINNED_ACCOUNT,
      signed_in: 'signed_in',
      plan_tier: null,
      availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
      credentials: [],
      now_ms: Date.now(),
    });

    await expect.poll(async () => (await shown()).length, { timeout: 15_000 }).toBe(2);
    // The origin switches notified nothing; the other device's crossing once.
    expect(await shown()).toEqual([
      {
        title: 'Account near its limit: al41-pinned',
        body: '5-hour window of al41-pinned is above 90 %.',
      },
      { title: 'Account available: al41-pinned', body: 'al41-pinned can be used again.' },
    ]);
    // No device id, hub name or percentage reached a notification.
    const text = JSON.stringify(await shown());
    for (const leaked of [EXECUTOR, OWN, 'al41-hub-invented', '95', '97']) {
      expect(text).not.toContain(leaked);
    }
  });
});

/**
 * AL46 (`specs/Handling-AH-URL-Scheme.md` § "URL shapes",
 * `specs/Account-Limits-Dashboard.md` § Electron app, "The deep link"):
 * `agent-harbor://account-limits` reaches the dashboard through each of the
 * app's real delivery paths. The link is handed to the app the way the
 * operating system hands it: on the command line at launch (Linux and
 * Windows), as a second instance's argv (Linux and Windows, app running) and
 * as macOS's `open-url` event. A test cannot click a link in a desktop
 * session, and must not register the scheme with this host's desktop, so the
 * last two are emitted on the app's own `app` object with the arguments
 * Electron passes; the app's listeners, parser and navigation are the real
 * ones. The single-instance lock is not taken in test mode (two test apps
 * must not collide), which is why the second instance is emitted rather than
 * launched.
 */
test.describe('Account limits deep link (AL46)', () => {
  test.skip(process.platform === 'win32', 'the fixture `ah` is a shell script');

  let server: MockServer | null = null;
  let app: ElectronApplication | undefined;
  let scratch: string | null = null;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    server?.kill();
    server = null;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  async function launch(extraArgs: string[]): Promise<Page> {
    server = await spawnMockServer();
    scratch = await mkdtemp(join(tmpdir(), 'ah-al46-electron-'));
    const fakeAh = await writeFakeAh(scratch, server.url);
    app = await electron.launch({
      executablePath: resolveElectronExecutable(),
      args: [
        ...ciChromiumArgs,
        join(__dirname, '../dist-electron/index.js'),
        `--user-data-dir=${join(scratch, 'user-data')}`,
        ...extraArgs,
      ],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: {
        ...process.env,
        NODE_ENV: 'test',
        WEBUI_URL: server.url,
        AH_BINARY: fakeAh,
        AH_GUI_TOKEN_WITH_WEBUI_URL: '1',
      },
    });
    const page = await app.firstWindow();
    await page.waitForSelector('#app', { timeout: 30_000 });
    return page;
  }

  async function expectDashboard(page: Page): Promise<void> {
    await expect(page).toHaveURL(/\/portal\/account-limits$/, { timeout: 30_000 });
    const dashboard = page.getByTestId('account-limits-page');
    await expect(dashboard).toBeVisible({ timeout: 30_000 });
    await expect(dashboard.locator('[data-account-id="claude:al21-work"]')).toBeVisible({
      timeout: 30_000,
    });
  }

  /** Back to the tasks view, the app's start page, through the WebUI's own router. */
  async function backToTasks(page: Page): Promise<void> {
    await page.goto(new URL('/', page.url()).toString());
    await expect(page).toHaveURL(/^http:\/\/[^/]+\/$/, { timeout: 30_000 });
  }

  test('agent-harbor://account-limits at launch opens the dashboard', async () => {
    // macOS delivers a launch link as `open-url`, covered below.
    test.skip(process.platform === 'darwin', 'macOS delivers the link as open-url');
    const page = await launch(['agent-harbor://account-limits']);
    await expectDashboard(page);
    // The launch link is not lost to the WebUI's own first load: it stays.
    await page.waitForTimeout(1_000);
    await expect(page).toHaveURL(/\/portal\/account-limits$/);
  });

  test('a running app opens the dashboard from a second instance and from open-url', async () => {
    const page = await launch([]);
    await expect(page).toHaveURL(/^http:\/\/[^/]+\/$/, { timeout: 30_000 });

    // A second instance with an unknown or hostile link: nothing is opened,
    // the app stays on its view.
    for (const link of [
      'agent-harbor://nonsense',
      'agent-harbor://account-limits/../admin',
      'agent-harbor://account-limits?next=https%3A%2F%2Fexample.invalid%2F',
    ]) {
      await app!.evaluate(({ app: electronApp }, url) => {
        electronApp.emit('second-instance', {}, ['/opt/agent-harbor/agent-harbor', url], '/');
      }, link);
    }
    await page.waitForTimeout(1_000);
    await expect(page).toHaveURL(/^http:\/\/[^/]+\/$/);

    // A second instance launched by the link (Linux and Windows).
    await app!.evaluate(({ app: electronApp }) => {
      electronApp.emit(
        'second-instance',
        {},
        ['/opt/agent-harbor/agent-harbor', '--', 'agent-harbor://account-limits'],
        '/',
      );
    });
    await expectDashboard(page);

    // macOS's `open-url`.
    await backToTasks(page);
    await app!.evaluate(({ app: electronApp }) => {
      electronApp.emit(
        'open-url',
        { preventDefault: () => undefined },
        'agent-harbor://account-limits',
      );
    });
    await expectDashboard(page);
  });

  test('the top bar menu has an Account limits entry that opens the dashboard', async () => {
    const page = await launch([]);
    await expect(page).toHaveURL(/^http:\/\/[^/]+\/$/, { timeout: 30_000 });
    // b90cd4cd3 (TDP-AREQ6/8) moved every destination into the top bar's
    // hamburger menu, which sits in the bar beside the Primary navigation;
    // the bar itself links to no portal page.
    const bar = page.getByRole('banner');
    await expect(bar.getByRole('link', { name: 'Account limits' })).toHaveCount(0);
    await bar.getByRole('button', { name: 'Menu' }).click();
    const entry = page.getByTestId('nav-hamburger-menu-panel').getByRole('link', {
      name: 'Account limits',
    });
    await expect(entry).toBeVisible();
    await entry.click();
    await expectDashboard(page);
  });

  /**
   * AL47 (`specs/WebUI-PRD.md` § "Portal navigation from the home screen",
   * `specs/Agent-Harbor-GUI.md` § App Navigation): the app's home screen
   * reaches every portal page the deployment offers. The mock server reports
   * local mode, so the top bar's menu (the hamburger menu of b90cd4cd3, which
   * lists every destination) holds exactly the local pages, and each one
   * opens from it.
   */
  test('the top bar menu lists the local portal pages and opens each', async () => {
    const page = await launch([]);
    await expect(page).toHaveURL(/^http:\/\/[^/]+\/$/, { timeout: 30_000 });
    const button = page.getByRole('banner').getByRole('button', { name: 'Menu' });
    const panel = page.getByTestId('nav-hamburger-menu-panel');
    // The menu opens with the app's own destinations; the portal pages follow
    // under the "Portal" heading, and that list is what AL47 is about.
    const portal = panel.getByRole('list', { name: 'Portal' });
    const local: Array<[string, RegExp]> = [
      ['Credentials', /\/portal\/credentials$/],
      ['Account limits', /\/portal\/account-limits$/],
      ['Documentation', /\/portal\/docs$/],
    ];

    for (const [name, url] of local) {
      await expect(button).toBeVisible({ timeout: 30_000 });
      await button.click();
      await expect(portal.getByRole('link')).toHaveText(local.map(([entry]) => entry));
      await portal.getByRole('link', { name, exact: true }).click();
      await expect(page).toHaveURL(url, { timeout: 30_000 });
      await backToTasks(page);
    }

    // The keyboard opens it too, and Escape closes it on the button.
    await button.focus();
    await page.keyboard.press('ArrowDown');
    await expect(panel.getByRole('link').first()).toBeFocused();
    await page.keyboard.press('Escape');
    await expect(panel).toHaveCount(0);
    await expect(button).toBeFocused();
  });
});

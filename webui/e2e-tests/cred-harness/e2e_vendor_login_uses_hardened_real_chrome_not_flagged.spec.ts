/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M2 verification — `test_vendor_login_uses_hardened_real_chrome_not_flagged`.
 *
 * Against a hermetic vendor that REFUSES automated browsers
 * (`flag_automation`: it reads `navigator.webdriver` off the sign-in form and the
 * user-agent header for `HeadlessChrome` / `Electron/` tokens), the login browser
 * launched with AH's login posture (`crates/ah-credentials/data/
 * login-browser-posture.json`, the same file the Rust launcher embeds) is NOT
 * flagged and completes the login, while the default automation launch IS flagged.
 * The same spec shows the login origin stays OUT of an inspecting proxy: a
 * counting HTTP proxy stands in for AH's MITM proxy, and the posture's
 * `--proxy-bypass-list` keeps `login.fixture.test` off it while an ordinary
 * origin still goes through it (and, as a control, without the bypass the login
 * origin does reach the proxy).
 *
 * Scope, honestly: this proves the suppressed signals against a vendor that
 * checks exactly those signals. Whether a real vendor accepts the posture
 * (fingerprint, TLS, behavioural checks) is a live question; the milestone's
 * NEEDS-LIVE notes carry it. The browser is the Nix Chromium the harness uses
 * for every spec, standing in for stock Chrome.
 */

import http from 'node:http';
import { chromium, test, expect, type Browser, type BrowserContext } from '@playwright/test';
import { CredMockServer } from './support/mock-server';
import { cleanUserAgent, launchArgs, loadPosture } from './support/login-posture';
import {
  authorizeUrl,
  callbackUri,
  codeFromRedirect,
  driveSignIn,
  exchangeCode,
  newPkce,
  reachedRedirect,
} from './support/vendor-login';

const LOGIN_HOST = 'login.fixture.test';
const APP_HOST = 'app.fixture.test';

let server: CredMockServer;
let port: string;

/** A counting forward proxy: stands in for AH's inspecting (MITM) proxy. */
class CountingProxy {
  readonly hosts: string[] = [];
  private readonly srv: http.Server;
  url = '';

  constructor(private readonly upstreamPort: string) {
    this.srv = http.createServer((req, res) => {
      const host = (req.headers.host ?? '').split(':')[0];
      this.hosts.push(host);
      const path =
        new URL(req.url ?? '/', 'http://x').pathname + new URL(req.url ?? '/', 'http://x').search;
      const upstream = http.request(
        {
          host: '127.0.0.1',
          port: Number(this.upstreamPort),
          method: req.method,
          path,
          headers: req.headers,
        },
        up => {
          res.writeHead(up.statusCode ?? 502, up.headers);
          up.pipe(res);
        },
      );
      upstream.on('error', () => {
        res.writeHead(502);
        res.end();
      });
      req.pipe(upstream);
    });
  }

  async start(): Promise<void> {
    await new Promise<void>(resolve => this.srv.listen(0, '127.0.0.1', resolve));
    const address = this.srv.address();
    if (!address || typeof address === 'string') throw new Error('proxy did not bind');
    this.url = `http://127.0.0.1:${address.port}`;
  }

  count(host: string): number {
    return this.hosts.filter(h => h === host).length;
  }

  async stop(): Promise<void> {
    await new Promise<void>(resolve => this.srv.close(() => resolve()));
  }
}

const COMMON_ARGS = [
  '--no-sandbox',
  '--disable-setuid-sandbox',
  '--disable-gpu',
  '--disable-dev-shm-usage',
  '--no-zygote',
  `--host-resolver-rules=MAP ${LOGIN_HOST} 127.0.0.1, MAP ${APP_HOST} 127.0.0.1`,
];

function launch(extra: {
  args?: string[];
  ignoreDefaultArgs?: string[];
  headless?: boolean;
}): Promise<Browser> {
  return chromium.launch({
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
    headless: extra.headless ?? true,
    ignoreDefaultArgs: extra.ignoreDefaultArgs,
    args: [...COMMON_ARGS, ...(extra.args ?? [])],
  });
}

async function codexAuthorize(context: BrowserContext): Promise<{
  page: import('@playwright/test').Page;
  pkce: ReturnType<typeof newPkce>;
  redirect: string;
}> {
  const redirect = callbackUri(server.baseUrl, 'openai');
  const pkce = newPkce();
  const page = await context.newPage();
  await page.goto(
    authorizeUrl(
      `http://${LOGIN_HOST}:${port}/vendor/openai/oauth/authorize`,
      'fixture-codex-cli-client',
      'openid profile offline_access',
      pkce,
      redirect,
    ),
  );
  return { page, pkce, redirect };
}

test.beforeAll(async () => {
  server = await CredMockServer.start();
  port = new URL(server.baseUrl).port;
});

test.afterAll(async () => {
  await server?.stop();
});

test.describe.configure({ mode: 'serial' });

test.describe('test_vendor_login_uses_hardened_real_chrome_not_flagged', () => {
  test.beforeEach(async () => {
    await server.setConfig({});
    await server.reset();
    await server.resetVendor();
    await server.setVendorConfig({ flag_automation: true });
  });

  test('a default automation launch is flagged by the vendor', async () => {
    const browser = await launch({ headless: true });
    try {
      const context = await browser.newContext();
      const { page } = await codexAuthorize(context);
      // The signals the vendor reads are raised.
      expect(await page.evaluate(() => navigator.webdriver)).toBe(true);
      await expect(
        driveSignIn(page, { until: p => p.url().includes('/oauth/callback') }),
      ).rejects.toThrow(/flagged the browser as automated/);
      expect((await server.vendorReport()).flagged_blocks).toBeGreaterThanOrEqual(1);
      expect((await server.vendorReport()).credentials_issued.openai).toBeUndefined();
    } finally {
      await browser.close();
    }
  });

  test('a forbidden user-agent token is flagged even with the launch flags hardened', async () => {
    const posture = loadPosture();
    const browser = await launch({
      args: launchArgs(posture, [LOGIN_HOST]),
      ignoreDefaultArgs: posture.ignored_default_args,
    });
    try {
      const version = browser.version();
      const forbidden = [
        `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/${version} Electron/33.0.0 Safari/537.36`,
        `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/${version} Safari/537.36`,
      ];
      for (const userAgent of forbidden) {
        const context = await browser.newContext({ userAgent });
        const { page } = await codexAuthorize(context);
        // The flags already suppress the webdriver signal; the token alone is flagged.
        expect(await page.evaluate(() => navigator.webdriver)).toBe(false);
        await expect(
          driveSignIn(page, { until: p => p.url().includes('/oauth/callback') }),
        ).rejects.toThrow(/flagged the browser as automated/);
        await context.close();
      }
      // The posture cleans exactly those tokens.
      for (const userAgent of forbidden) {
        expect(
          loadPosture().forbidden_user_agent_tokens.some(t =>
            cleanUserAgent(posture, userAgent).includes(t),
          ),
        ).toBe(false);
      }
    } finally {
      await browser.close();
    }
  });

  test('the posture launch is not flagged and completes the login', async () => {
    const posture = loadPosture();
    const proxy = new CountingProxy(port);
    await proxy.start();
    // A headless browser's own user agent, cleaned of the forbidden tokens.
    const probe = await launch({ headless: true });
    const headlessUserAgent = `Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/${probe.version()} Safari/537.36`;
    await probe.close();
    const userAgent = cleanUserAgent(posture, headlessUserAgent);
    expect(userAgent).toContain(`Chrome/${probe.version()}`);
    expect(posture.forbidden_user_agent_tokens.some(t => userAgent.includes(t))).toBe(false);

    const browser = await launch({
      args: [...launchArgs(posture, [LOGIN_HOST]), `--proxy-server=${proxy.url}`],
      ignoreDefaultArgs: posture.ignored_default_args,
    });
    try {
      const context = await browser.newContext({ userAgent });
      const { page, pkce, redirect } = await codexAuthorize(context);
      expect(await page.evaluate(() => navigator.webdriver)).toBe(false);
      await driveSignIn(page, { until: reachedRedirect(redirect), expectedClient: 'Codex CLI' });
      // The CLI redeems the code from its own process, not through the browser.
      const tokens = await exchangeCode(
        server.vendorUrl('openai', 'oauth/token'),
        'fixture-codex-cli-client',
        codeFromRedirect(page.url(), pkce),
        pkce,
        redirect,
      );
      expect(String(tokens.access_token)).toContain('fixture-openai-access-');
      const report = await server.vendorReport();
      expect(report.flagged_blocks).toBe(0);
      expect(report.credentials_issued.openai).toBe(1);

      // The login origin never went through the inspecting proxy; an ordinary
      // origin does.
      expect(proxy.count(LOGIN_HOST)).toBe(0);
      const other = await context.newPage();
      await other.goto(`http://${APP_HOST}:${port}/`);
      await expect(other.getByTestId('mock-index')).toBeVisible();
      expect(proxy.count(APP_HOST)).toBeGreaterThan(0);
    } finally {
      await browser.close();
      await proxy.stop();
    }
  });

  test('control: without the bypass rule the login origin does reach the proxy', async () => {
    const posture = loadPosture();
    const proxy = new CountingProxy(port);
    await proxy.start();
    const browser = await launch({
      // The posture's signal flags, but no login-host bypass.
      args: [...launchArgs(posture, []), `--proxy-server=${proxy.url}`],
      ignoreDefaultArgs: posture.ignored_default_args,
    });
    try {
      const context = await browser.newContext();
      await codexAuthorize(context);
      expect(proxy.count(LOGIN_HOST)).toBeGreaterThan(0);
    } finally {
      await browser.close();
      await proxy.stop();
    }
  });
});

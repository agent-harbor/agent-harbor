/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for `deep-link-navigation.ts`: when and where an
 * `agent-harbor://` link's route is loaded (AL46,
 * `specs/Handling-AH-URL-Scheme.md` § "Delivery in the Electron app").
 *
 * Mock justification: the window is a recording fake of
 * `DeepLinkWindowHost` (app readiness, window existence, the URLs loaded),
 * because a real `BrowserWindow` needs Electron's main process and a display.
 * The parser, the route table and the navigator are the real ones; the real
 * window is exercised by `tests/account-limits.spec.ts` (AL46) under Xvfb.
 */

import { test, expect } from '@playwright/test';

import {
  DeepLinkNavigator,
  findDeepLinkInArgv,
  isSafeWebuiRoute,
  type DeepLinkWindowHost,
} from '../deep-link-navigation';

const WEBUI = 'http://127.0.0.1:48123/';
const ORIGIN = 'http://127.0.0.1:48123';

class FakeWindowHost implements DeepLinkWindowHost {
  ready = true;
  window = true;
  loaded: string[] = [];
  created = 0;
  revealed = 0;

  isAppReady(): boolean {
    return this.ready;
  }
  hasWindow(): boolean {
    return this.window;
  }
  createWindow(): void {
    this.created += 1;
    this.window = true;
  }
  revealWindow(): void {
    this.revealed += 1;
  }
  loadUrl(url: string): void {
    this.loaded.push(url);
  }
}

function setup(): { host: FakeWindowHost; nav: DeepLinkNavigator } {
  const host = new FakeWindowHost();
  return { host, nav: new DeepLinkNavigator(host) };
}

test.describe('DeepLinkNavigator (AL46)', () => {
  test('a running app with its WebUI loaded opens the account limits dashboard at once', () => {
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    expect(nav.openUrl('agent-harbor://account-limits')).toEqual({
      kind: 'navigated',
      url: `${ORIGIN}/portal/account-limits`,
    });
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
    expect(host.revealed).toBe(1);
  });

  test('a link that arrives while the first WebUI page loads waits for it', () => {
    // Linux and Windows cold start: the window exists and is loading.
    const { host, nav } = setup();
    expect(nav.openUrl('agent-harbor://account-limits')).toEqual({
      kind: 'queued',
      route: '/portal/account-limits',
    });
    expect(host.loaded).toEqual([]);
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
    expect(nav.pending()).toBeNull();
    // Loaded once: a later page load does not repeat it.
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toHaveLength(1);
  });

  test('a link before the app is ready (macOS launch by open-url) waits for the window', () => {
    const { host, nav } = setup();
    host.ready = false;
    host.window = false;
    expect(nav.openUrl('agent-harbor://account-limits').kind).toBe('queued');
    // No window can be created before `ready`.
    expect(host.created).toBe(0);
    host.ready = true;
    host.window = true;
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
  });

  test('with no window (macOS, last window closed) a window is created and then navigated', () => {
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    host.window = false;
    nav.windowClosed();
    expect(nav.openUrl('agent-harbor://account-limits').kind).toBe('queued');
    expect(host.created).toBe(1);
    expect(host.revealed).toBe(1);
    expect(host.loaded).toEqual([]);
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
  });

  test('the newest waiting link wins', () => {
    const { host, nav } = setup();
    nav.openUrl('agent-harbor://task/abc123');
    nav.openUrl('agent-harbor://account-limits');
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
  });

  test('the newest link wins before ready too, and a window is created only once', () => {
    // macOS: two `open-url` events before `ready`, then the window loads.
    const { host, nav } = setup();
    host.ready = false;
    host.window = false;
    nav.openUrl('agent-harbor://account-limits');
    nav.openUrl('agent-harbor://task/abc123');
    host.ready = true;
    host.window = true;
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toEqual([`${ORIGIN}/tasks/abc123`]);

    // macOS with the window closed: two links create one window, the newest loads.
    host.window = false;
    nav.windowClosed();
    host.loaded = [];
    nav.openUrl('agent-harbor://task/abc123');
    nav.openUrl('agent-harbor://account-limits');
    expect(host.created).toBe(1);
    nav.webuiLoaded(WEBUI);
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
  });

  test('the origin is the loaded WebUI origin, never a path or query of it', () => {
    const { host, nav } = setup();
    nav.webuiLoaded('http://127.0.0.1:48123/tasks?view=board#x');
    nav.openUrl('agent-harbor://account-limits');
    expect(host.loaded).toEqual([`${ORIGIN}/portal/account-limits`]);
  });

  test('a page that is not an http(s) WebUI page does not set the origin', () => {
    const { host, nav } = setup();
    for (const notWebui of ['data:text/html,<p>error</p>', 'file:///tmp/x.html', 'not a url']) {
      expect(nav.webuiLoaded(notWebui)).toBeNull();
    }
    expect(nav.openUrl('agent-harbor://account-limits').kind).toBe('queued');
    expect(host.loaded).toEqual([]);
  });

  test('an unknown link opens nothing and leaves a waiting route alone', () => {
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    for (const link of [
      'agent-harbor://nonsense',
      'agent-harbor://portal/not-a-page', // well formed, but not in PORTAL_PAGES
      'agent-harbor://create?spec=x',
      'https://example.invalid/portal/account-limits',
    ]) {
      expect(nav.openUrl(link).kind, link).toBe('refused');
    }
    expect(host.loaded).toEqual([]);
    expect(host.revealed).toBe(0);
  });

  test('a portal page link loads that page on the WebUI origin, as the alias does', () => {
    // M10 (AUL-AREQ1): portal/<page> is served from the table. The route is
    // loaded on the origin the app itself loaded, never one from the link.
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    expect(nav.openUrl('agent-harbor://portal/account-limits').kind).toBe('navigated');
    expect(nav.openUrl('agent-harbor://account-limits').kind).toBe('navigated');
    expect(host.loaded).toEqual([
      `${ORIGIN}/portal/account-limits`,
      `${ORIGIN}/portal/account-limits`,
    ]);
  });

  test('hostile account limits links are refused before any navigation', () => {
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    for (const link of [
      'agent-harbor://account-limits/../admin',
      'agent-harbor://account-limits/%2e%2e/admin',
      'agent-harbor://account-limits%2f..%2fadmin',
      'agent-harbor://account-limits\\..\\admin',
      'agent-harbor://account-limits?next=https%3A%2F%2Fexample.invalid%2F',
      'agent-harbor://account-limits?account=claude%3Awork-a',
      'agent-harbor://account-limits#frag',
      'agent-harbor://ACCOUNT-LIMITS',
      'agent-harbor://account%2Dlimits',
      'agent-harbor://account‐limits',
      'agent-harbor://account-limits%00',
      'agent-harbor://account-limits:8080',
      'agent-harbor://user:pw@account-limits',
      'agent-harbor:///account-limits',
      'agent-harbor:account-limits',
      'agent-harbor://example.invalid/account-limits',
      '',
    ]) {
      expect(nav.openUrl(link).kind, JSON.stringify(link)).toBe('refused');
    }
    expect(host.loaded).toEqual([]);
  });

  test('a route that could leave the WebUI origin is refused', () => {
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    for (const route of [
      '//example.invalid/portal',
      '/\\example.invalid',
      'https://example.invalid/',
      'portal/account-limits',
      '/portal/account limits',
      '/portal/account-limits\n',
      '',
    ]) {
      expect(isSafeWebuiRoute(route), JSON.stringify(route)).toBe(false);
      expect(nav.openRoute(route).kind).toBe('refused');
    }
    expect(host.loaded).toEqual([]);
    expect(isSafeWebuiRoute('/portal/account-limits#claude%3Awork-a')).toBe(true);
    expect(isSafeWebuiRoute('/tasks/abc123?feedback=fb-1')).toBe(true);
  });

  test('a route whose path has a dot segment is refused, plain or percent-encoded', () => {
    // The browser resolves `.` and `..` (and `%2e`, case-insensitively) before
    // it loads the path, so such a route names another page than it reads.
    const { host, nav } = setup();
    nav.webuiLoaded(WEBUI);
    for (const route of [
      '/..',
      '/tasks/..',
      '/tasks/../portal/settings',
      '/portal/./account-limits',
      '/tasks/%2e%2e/admin',
      '/tasks/.%2E/admin',
      '/tasks/%2E/admin',
      '/tasks/abc/..?feedback=fb-1',
      '/tasks/abc/..#x',
    ]) {
      expect(isSafeWebuiRoute(route), JSON.stringify(route)).toBe(false);
      expect(nav.openRoute(route).kind).toBe('refused');
    }
    expect(host.loaded).toEqual([]);
    // Dots inside a segment, and in the query or fragment, are not segments.
    expect(isSafeWebuiRoute('/tasks/a..b')).toBe(true);
    expect(isSafeWebuiRoute('/tasks/abc123?feedback=../x')).toBe(true);
    expect(isSafeWebuiRoute('/portal/account-limits#..')).toBe(true);
  });
});

test.describe('findDeepLinkInArgv (AL46)', () => {
  test('finds the link in a launch or second-instance command line', () => {
    expect(
      findDeepLinkInArgv([
        '/opt/agent-harbor/agent-harbor',
        '--no-sandbox',
        'agent-harbor://account-limits',
      ]),
    ).toBe('agent-harbor://account-limits');
    expect(
      findDeepLinkInArgv(['/opt/agent-harbor/agent-harbor', '--', 'AGENT-HARBOR://account-limits']),
    ).toBe('AGENT-HARBOR://account-limits');
  });

  test('ignores arguments that only mention the scheme', () => {
    expect(findDeepLinkInArgv(['/opt/agent-harbor/agent-harbor'])).toBeNull();
    expect(
      findDeepLinkInArgv([
        '/opt/agent-harbor/agent-harbor',
        '--open=agent-harbor://account-limits',
        'xagent-harbor://account-limits',
      ]),
    ).toBeNull();
  });
});

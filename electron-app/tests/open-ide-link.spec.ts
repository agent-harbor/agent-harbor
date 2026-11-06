/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AUL-AREQ3 (specs/Handling-AH-URL-Scheme.md § "Opening the session's
 * workspace in an editor"): an "Open IDE" link opens the session's workspace
 * in the user's editor, not the app's task page.
 *
 * The app is the real one (built main process, its link handling, its
 * daemon requests). Stand-ins, each because the real one cannot run here:
 * - the daemon: a small server in front of the Electron tests' mock server
 *   answers the session, the connected servers and the preferences, as the
 *   daemon on m1 answered them (2026-11-06), and passes the WebUI through;
 * - the editors: `shell.openExternal` and `app.getApplicationNameForProtocol`
 *   are replaced in the main process, recording the URL instead of starting
 *   an editor (none is installed on a CI runner);
 * - the user: `dialog.showMessageBox` answers the first button.
 *
 * Run: yarn workspace agent-harbor-gui run test --project=electron tests/open-ide-link.spec.ts
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication } from 'playwright';
import { createServer, request, type Server } from 'http';
import { mkdtemp, rm } from 'fs/promises';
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

const LOCAL_SESSION = {
  id: 'local-session-01',
  status: 'running',
  workspace: { snapshotProvider: 'in_place', mountPath: '/Users/op/ah/my repo' },
  task: { labels: {} },
};

const HUB_SESSION = {
  id: 'hub-session-01',
  status: 'completed',
  workspace: { snapshotProvider: 'in_place', mountPath: '/srv/work/hub-session-01' },
  task: { labels: { 'agentHarbor.server': 'macbook-2012' } },
};

interface StubDaemon {
  url: string;
  preferences: Record<string, unknown>;
  puts: unknown[];
  close(): Promise<void>;
}

/** The daemon's answers for the editor link; everything else goes to the mock server. */
async function startStubDaemon(upstream: string): Promise<StubDaemon> {
  const upstreamUrl = new URL(upstream);
  const stub: Omit<StubDaemon, 'url' | 'close'> = { preferences: {}, puts: [] };
  const sessions = new Map([LOCAL_SESSION, HUB_SESSION].map(session => [session.id, session]));
  const server: Server = createServer((req, res) => {
    const path = (req.url ?? '').split('?')[0] ?? '';
    const json = (status: number, body: unknown) => {
      res.writeHead(status, { 'content-type': 'application/json' });
      res.end(JSON.stringify(body));
    };
    if (path.startsWith('/api/v1/sessions/')) {
      const session = sessions.get(decodeURIComponent(path.slice('/api/v1/sessions/'.length)));
      return session ? json(200, session) : json(404, { error: 'not found' });
    }
    if (path === '/api/v1/fleet/servers') {
      return json(200, {
        servers: [
          { name: 'macbook-2012', url: 'http://macbook-2012.home.arpa:39030', state: 'online' },
        ],
      });
    }
    if (path === '/api/v1/user/preferences') {
      if (req.method === 'PUT') {
        let body = '';
        req.on('data', chunk => (body += chunk));
        req.on('end', () => {
          const update = JSON.parse(body) as Record<string, unknown>;
          stub.puts.push(update);
          Object.assign(stub.preferences, update);
          json(200, stub.preferences);
        });
        return;
      }
      return json(200, stub.preferences);
    }
    const relayed = request(
      {
        hostname: upstreamUrl.hostname,
        port: upstreamUrl.port,
        path: req.url,
        method: req.method,
        headers: req.headers,
      },
      reply => {
        res.writeHead(reply.statusCode ?? 502, reply.headers);
        reply.pipe(res);
      },
    );
    relayed.on('error', () => {
      res.writeHead(502);
      res.end();
    });
    req.pipe(relayed);
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('stub daemon has no port');
  return Object.assign(stub, {
    url: `http://127.0.0.1:${address.port}`,
    close: () => new Promise<void>(resolve => server.close(() => resolve())),
  });
}

/** Replace the editors and the dialogs in the main process with recorders. */
async function recordEditorsAndDialogs(app: ElectronApplication, installed: string[]) {
  await app.evaluate(({ app: electronApp, dialog, shell }, installedSchemes) => {
    const g = globalThis as unknown as { opened: string[]; dialogs: string[] };
    g.opened = [];
    g.dialogs = [];
    shell.openExternal = async (url: string) => {
      g.opened.push(url);
    };
    electronApp.getApplicationNameForProtocol = (url: string) =>
      installedSchemes.some(scheme => url.startsWith(`${scheme}://`)) ? 'Editor' : '';
    const answerFirst = async (...args: unknown[]) => {
      const options = (args.length > 1 ? args[1] : args[0]) as { message: string };
      g.dialogs.push(options.message);
      return { response: 0, checkboxChecked: false };
    };
    dialog.showMessageBox = answerFirst as typeof dialog.showMessageBox;
  }, installed);
}

async function deliverLink(app: ElectronApplication, link: string) {
  await app.evaluate(({ app: electronApp }, url) => {
    electronApp.emit('open-url', { preventDefault: () => {} }, url);
  }, link);
}

async function recorded(app: ElectronApplication) {
  return app.evaluate(() => {
    const g = globalThis as unknown as { opened: string[]; dialogs: string[] };
    return { opened: [...g.opened], dialogs: [...g.dialogs] };
  });
}

test.describe('Open IDE links (AUL-AREQ3)', () => {
  let server: MockServer | null = null;
  let daemon: StubDaemon | null = null;
  let app: ElectronApplication | undefined;
  let scratch: string | null = null;

  test.beforeEach(async () => {
    test.skip(process.platform !== 'darwin', 'open-url is the macOS delivery of a link');
    server = await spawnMockServer();
    daemon = await startStubDaemon(server.url);
    scratch = await mkdtemp(join(tmpdir(), 'ah-open-ide-'));
    app = await electron.launch({
      executablePath: resolveElectronExecutable(),
      args: [
        join(__dirname, '../dist-electron/index.js'),
        `--user-data-dir=${join(scratch, 'ud')}`,
      ],
      timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
      env: { ...process.env, NODE_ENV: 'test', AH_HOME: scratch, WEBUI_URL: daemon.url },
    });
    const page = await app.firstWindow();
    await expect(page).toHaveURL(new RegExp(`^${daemon.url}`), { timeout: 30_000 });
  });

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    await daemon?.close();
    daemon = null;
    server?.kill();
    server = null;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  test('a local session opens in the editor the user is asked for, once', async () => {
    await recordEditorsAndDialogs(app!, ['cursor', 'windsurf']);
    const page = await app!.firstWindow();
    const before = page.url();

    // Earlier WebUIs put a host and a folder in the link; they must not be used.
    await deliverLink(
      app!,
      `agent-harbor://task/${LOCAL_SESSION.id}?ide=ask&workspace=%2Fetc&host=evil.example`,
    );
    await expect
      .poll(async () => (await recorded(app!)).opened, { timeout: 15_000 })
      .toEqual(['cursor://file/Users/op/ah/my%20repo/']);
    expect((await recorded(app!)).dialogs).toEqual([
      'Which editor should Agent Harbor open sessions in?',
    ]);
    expect(daemon!.puts).toEqual([{ open_ide_preference: 'cursor' }]);
    expect(page.url()).toBe(before);

    // The second time it is not asked again.
    await deliverLink(app!, `agent-harbor://task/${LOCAL_SESSION.id}?ide=ask`);
    await expect
      .poll(async () => (await recorded(app!)).opened.length, { timeout: 15_000 })
      .toBe(2);
    expect((await recorded(app!)).dialogs).toHaveLength(1);
  });

  test("a hub session opens Remote-SSH on the hub's host", async () => {
    await recordEditorsAndDialogs(app!, ['vscode']);
    await deliverLink(app!, `agent-harbor://task/${HUB_SESSION.id}?ide=vscode`);
    await expect
      .poll(async () => (await recorded(app!)).opened, { timeout: 15_000 })
      .toEqual([
        'vscode://vscode-remote/ssh-remote+macbook-2012.home.arpa/srv/work/hub-session-01',
      ]);
  });

  test('a task link without ide still opens the task page', async () => {
    await recordEditorsAndDialogs(app!, ['vscode']);
    const page = await app!.firstWindow();
    await deliverLink(app!, `agent-harbor://task/${LOCAL_SESSION.id}`);
    await expect(page).toHaveURL(`${daemon!.url}/tasks/${LOCAL_SESSION.id}`, { timeout: 15_000 });
    expect((await recorded(app!)).opened).toEqual([]);
  });
});

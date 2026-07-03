/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect, chromium } from '@playwright/test';
import { createServer, type IncomingMessage, type ServerResponse } from 'http';
import { mkdtemp, mkdir, appendFile, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import {
  execSync,
  spawn,
  type ChildProcess,
  type ChildProcessWithoutNullStreams,
} from 'child_process';
import { createInterface } from 'readline';
import { resolveElectronExecutable } from './helpers/electron-path';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const ciChromiumArgs = process.env.CI
  ? ['--no-sandbox', '--disable-dev-shm-usage', '--no-zygote']
  : [];

type RpcResponse = {
  jsonrpc: '2.0';
  result?: unknown;
  error?: { code: number; message: string };
  id: number | string | null;
};

function resolveChromiumExecutable(): string | null {
  if (process.env.CHROMIUM_PATH) {
    return process.env.CHROMIUM_PATH;
  }
  for (const candidate of [
    'chromium',
    'chromium-browser',
    'google-chrome',
    'google-chrome-stable',
  ]) {
    try {
      return execSync(`which ${candidate}`, { encoding: 'utf-8' }).trim();
    } catch {
      continue;
    }
  }
  return null;
}

function resolveXvfbExecutable(): string | null {
  for (const candidate of ['Xvfb', 'xvfb']) {
    try {
      return execSync(`which ${candidate}`, { encoding: 'utf-8' }).trim();
    } catch {
      continue;
    }
  }
  return null;
}

async function startVirtualDisplay(logPath: string): Promise<{
  display: string;
  close: () => Promise<void>;
}> {
  const xvfbExecutable = resolveXvfbExecutable();
  if (!xvfbExecutable) {
    throw new Error(`Xvfb is required when no DISPLAY is available; log=${logPath}`);
  }

  const displayNumber = 91 + Math.floor(Math.random() * 100);
  const display = `:${displayNumber}`;
  const child = spawn(
    xvfbExecutable,
    [display, '-screen', '0', '1280x900x24', '-nolisten', 'tcp', '-ac'],
    {
      env: process.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  );

  createInterface({ input: child.stdout }).on('line', line => {
    void appendFile(logPath, `xvfb stdout ${line}\n`);
  });
  createInterface({ input: child.stderr }).on('line', line => {
    void appendFile(logPath, `xvfb stderr ${line}\n`);
  });

  const deadline = Date.now() + 10_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`Xvfb exited before becoming ready (code=${child.exitCode}); log=${logPath}`);
    }
    try {
      execSync(`xdpyinfo -display ${display}`, {
        stdio: 'ignore',
        env: process.env,
      });
      return {
        display,
        close: async () => {
          child.kill('SIGTERM');
          await new Promise(resolve => child.once('exit', resolve));
        },
      };
    } catch {
      await new Promise(resolve => setTimeout(resolve, 100));
    }
  }

  child.kill('SIGTERM');
  throw new Error(`timed out waiting for Xvfb display ${display}; log=${logPath}`);
}

async function startCrossreadServer(logPath: string): Promise<{
  baseUrl: string;
  close: () => Promise<void>;
}> {
  const server = createServer((req: IncomingMessage, res: ServerResponse) => {
    void appendFile(logPath, `server ${req.method} ${req.url}\n`);
    const cookies = req.headers.cookie ?? '';
    const authenticated = cookies.includes('ah_session=ok');

    if (req.url?.startsWith('/login')) {
      res.writeHead(302, {
        'Set-Cookie': 'ah_session=ok; Path=/; HttpOnly; SameSite=Lax',
        Location: '/app',
      });
      res.end();
      return;
    }

    if (req.url?.startsWith('/app')) {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      if (authenticated) {
        res.end(`<!doctype html>
          <html>
            <body>
              <nav aria-label="Chat history"></nav>
              <button data-testid="profile-button">Test User</button>
            </body>
          </html>`);
      } else {
        res.end(`<!doctype html>
          <html>
            <body>
              <button data-testid="login-button">Log in</button>
            </body>
          </html>`);
      }
      return;
    }

    res.writeHead(404);
    res.end('not found');
  });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject);
      resolve();
    });
  });
  const address = server.address();
  if (!address || typeof address === 'string') {
    throw new Error(`unexpected server address; log=${logPath}`);
  }

  return {
    baseUrl: `http://127.0.0.1:${address.port}`,
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.close(error => (error ? reject(error) : resolve()));
      }),
  };
}

class AutomationRpcClient {
  private nextId = 1;
  private readonly child: ChildProcessWithoutNullStreams;
  private readonly pending = new Map<
    number,
    {
      resolve: (response: RpcResponse) => void;
      reject: (error: Error) => void;
      timeout: NodeJS.Timeout;
    }
  >();

  constructor(
    child: ChildProcessWithoutNullStreams,
    private readonly logPath: string,
  ) {
    this.child = child;

    const stdout = createInterface({ input: child.stdout });
    stdout.on('line', line => {
      void appendFile(this.logPath, `rpc stdout ${line}\n`);
      let parsed: RpcResponse | null = null;
      try {
        parsed = JSON.parse(line) as RpcResponse;
      } catch {
        return;
      }
      if (parsed.id === null || typeof parsed.id !== 'number') {
        return;
      }
      const pending = this.pending.get(parsed.id);
      if (!pending) {
        return;
      }
      clearTimeout(pending.timeout);
      this.pending.delete(parsed.id);
      pending.resolve(parsed);
    });

    const stderr = createInterface({ input: child.stderr });
    stderr.on('line', line => {
      void appendFile(this.logPath, `rpc stderr ${line}\n`);
    });

    child.once('exit', code => {
      for (const [id, pending] of this.pending) {
        clearTimeout(pending.timeout);
        pending.reject(
          new Error(
            `automation RPC exited before response ${id} (code=${code}); log=${this.logPath}`,
          ),
        );
      }
      this.pending.clear();
    });
  }

  async waitForReady(): Promise<void> {
    const deadline = Date.now() + 30_000;
    while (Date.now() < deadline) {
      try {
        const response = await this.call('ping', {}, 5_000);
        if (response.result === 'pong') {
          return;
        }
      } catch {
        await new Promise(resolve => setTimeout(resolve, 250));
      }
    }
    throw new Error(`automation RPC did not become ready; log=${this.logPath}`);
  }

  call(method: string, params: unknown, timeoutMs: number): Promise<RpcResponse> {
    const id = this.nextId++;
    const payload = JSON.stringify({ jsonrpc: '2.0', method, params, id });
    void appendFile(this.logPath, `rpc stdin ${payload}\n`);
    this.child.stdin.write(`${payload}\n`);
    return new Promise<RpcResponse>((resolve, reject) => {
      const timeout = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`timed out waiting for RPC ${method}; log=${this.logPath}`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timeout });
    });
  }

  async shutdown(): Promise<void> {
    try {
      await this.call('shutdown', {}, 10_000);
    } catch {
      this.child.kill('SIGTERM');
    }
  }
}

test('real_browser_session_readable_by_electron_linux', async () => {
  test.skip(process.platform !== 'linux', 'Linux-only cross-read verification');

  const chromiumExecutable = resolveChromiumExecutable();
  test.skip(!chromiumExecutable, 'System Chromium is required for the cross-read test');

  const electronExecutable = resolveElectronExecutable();
  test.skip(!electronExecutable, 'Electron executable is required for the cross-read test');
  test.skip(
    !process.env.DISPLAY && !process.env.WAYLAND_DISPLAY && !resolveXvfbExecutable(),
    'A graphical display or Xvfb is required for Electron automation verification',
  );

  const tempRoot = await mkdtemp(join(tmpdir(), 'ah-session-crossread-linux-'));
  const logPath = join(tempRoot, 'real_browser_session_readable_by_electron_linux.log');
  await writeFile(logPath, 'test=real_browser_session_readable_by_electron_linux\n');

  const server = await startCrossreadServer(logPath);
  const profilesDir = join(tempRoot, 'agent-browser-profiles');
  const profilePath = join(profilesDir, 'default');
  const chromiumProfilePath = join(profilePath, 'browsers', 'chromium');
  await mkdir(chromiumProfilePath, { recursive: true });

  let rpcClient: AutomationRpcClient | null = null;
  let virtualDisplay: { display: string; close: () => Promise<void> } | null = null;

  try {
    if (!process.env.DISPLAY && !process.env.WAYLAND_DISPLAY) {
      virtualDisplay = await startVirtualDisplay(logPath);
    }

    const context = await chromium.launchPersistentContext(chromiumProfilePath, {
      executablePath: chromiumExecutable ?? undefined,
      headless: false,
      env: {
        ...process.env,
        ...(virtualDisplay ? { DISPLAY: virtualDisplay.display } : {}),
      },
      args: ['--password-store=basic', ...ciChromiumArgs],
    });
    const page = context.pages()[0] ?? (await context.newPage());
    await page.goto(`${server.baseUrl}/login`, { waitUntil: 'domcontentloaded' });
    await expect
      .poll(() => page.locator('[data-testid="profile-button"]').textContent(), {
        timeout: 15_000,
        message: `Chromium login page never reached authenticated state; log=${logPath}`,
      })
      .toBe('Test User');
    await context.close();

    const electronChild = spawn(
      electronExecutable!,
      [
        ...ciChromiumArgs,
        join(__dirname, '../dist-electron/index.js'),
        '--automation-mode',
        '--remote-debugging-port=0',
        `--profile-path=${profilePath}`,
      ],
      {
        env: {
          ...process.env,
          NODE_ENV: 'test',
          ...(virtualDisplay ? { DISPLAY: virtualDisplay.display } : {}),
          AGENT_BROWSER_PROFILES_DIR: profilesDir,
          AH_AUTOMATION_PROVIDER_URL_OVERRIDES: JSON.stringify({
            chatgpt: `${server.baseUrl}/app`,
          }),
        },
        stdio: ['pipe', 'pipe', 'pipe'],
      },
    );

    rpcClient = new AutomationRpcClient(electronChild, logPath);
    await rpcClient.waitForReady();
    const response = await rpcClient.call(
      'verifyLoginStatus',
      {
        provider: 'chatgpt',
        profilePath,
        options: { timeout: 30 },
      },
      30_000,
    );

    expect(response.error, `verifyLoginStatus returned an error; log=${logPath}`).toBeUndefined();
    expect(response.result).toMatchObject({
      status: 'authenticated',
      username: 'Test User',
    });
  } finally {
    if (rpcClient) {
      await rpcClient.shutdown();
    }
    if (virtualDisplay) {
      await virtualDisplay.close();
    }
    await server.close();
  }
});

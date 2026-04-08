/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spawn the WebUI mock server with dynamic port allocation.
 *
 * Uses PORT=0 so the OS assigns an ephemeral port, then reads the
 * machine-parseable announcement line from stdout to discover it.
 * See docs/contributors/how-to-solve-test-concurrency-issues.md
 */

import { spawn, ChildProcess } from 'child_process';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { createInterface } from 'readline';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const PORT_ANNOUNCEMENT_PREFIX = '[mock-server] listening on port ';

export interface MockServer {
  /** The dynamically assigned port. */
  port: number;
  /** Base URL including the dynamic port (e.g. http://localhost:54321). */
  url: string;
  /** Kill the server process. Safe to call multiple times. */
  kill: () => void;
}

/**
 * Spawn the mock server on an OS-assigned ephemeral port.
 *
 * The returned `kill()` is also registered on `process.on('exit')` so the
 * server is cleaned up even if the test crashes or times out.
 */
export async function spawnMockServer(env?: Record<string, string>): Promise<MockServer> {
  const mockServerPath = join(__dirname, '../../../webui/mock-server');
  const mockServerScript = join(mockServerPath, 'dist/index.js');

  const child: ChildProcess = spawn('node', [mockServerScript], {
    cwd: mockServerPath,
    stdio: ['ignore', 'pipe', 'inherit'],
    env: { ...process.env, ...env, PORT: '0', QUIET_MODE: 'true' },
  });

  const port = await discoverPort(child);
  const url = `http://localhost:${port}`;

  // Wait for health endpoint to be ready
  await waitForHealth(url);

  // Guarantee cleanup — even if the test hard-crashes.
  let killed = false;
  const kill = () => {
    if (!killed) {
      killed = true;
      child.kill();
      process.removeListener('exit', kill);
    }
  };
  process.on('exit', kill);

  return { port, url, kill };
}

async function discoverPort(child: ChildProcess): Promise<number> {
  return new Promise<number>((resolve, reject) => {
    const timeout = setTimeout(() => {
      child.kill();
      reject(new Error('Mock server did not print port announcement within 10s'));
    }, 10_000);

    const rl = createInterface({ input: child.stdout! });
    rl.on('line', (line: string) => {
      if (line.startsWith(PORT_ANNOUNCEMENT_PREFIX)) {
        const port = parseInt(line.slice(PORT_ANNOUNCEMENT_PREFIX.length).trim(), 10);
        clearTimeout(timeout);
        rl.close();
        resolve(port);
      }
    });

    child.on('exit', code => {
      clearTimeout(timeout);
      reject(new Error(`Mock server exited with code ${code} before printing port`));
    });
  });
}

async function waitForHealth(baseUrl: string, maxRetries = 60, intervalMs = 100): Promise<void> {
  const healthUrl = `${baseUrl}/health`;
  for (let i = 0; i < maxRetries; i++) {
    try {
      const res = await fetch(healthUrl);
      if (res.ok) return;
    } catch {
      // not ready yet
    }
    await new Promise(r => setTimeout(r, intervalMs));
  }
  throw new Error(`Mock server at ${healthUrl} not ready after ${maxRetries * intervalMs}ms`);
}

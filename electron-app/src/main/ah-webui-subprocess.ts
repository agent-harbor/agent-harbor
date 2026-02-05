/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manages the `ah webui` subprocess that serves the WebUI for the Electron app.
 *
 * On startup, this module:
 * 1. Finds the correct `ah` binary for the current architecture
 * 2. Spawns `ah webui` on a random available port
 * 3. Waits for the server to be ready
 * 4. Returns the URL to load in the BrowserWindow
 *
 * On shutdown, the subprocess is killed automatically.
 */

import { spawn, ChildProcess } from 'child_process';
import { join } from 'path';
import { app } from 'electron';
import { createServer } from 'net';

// Subprocess state
let ahProcess: ChildProcess | null = null;
let webuiPort: number | null = null;

/**
 * Get path to the bundled `ah` binary for the current architecture.
 * In development, falls back to system PATH.
 */
function getAhBinaryPath(): string {
  // In packaged app, binaries are in resources/cli/
  if (app.isPackaged) {
    const resourcesPath = process.resourcesPath;
    const arch = process.arch === 'arm64' ? 'arm64' : 'x64';
    const binaryName = process.platform === 'win32' ? `ah-${arch}.exe` : `ah-${arch}`;
    return join(resourcesPath, 'cli', binaryName);
  }

  // In development, try common locations or fall back to PATH
  // Check if AH_BINARY environment variable is set
  if (process.env.AH_BINARY) {
    return process.env.AH_BINARY;
  }

  // Development: assume `ah` is in PATH or use cargo target
  // This allows running `just electron-dev` with locally built binaries
  const targetDir = join(__dirname, '..', '..', '..', '..', 'target');
  const debugBinary = join(targetDir, 'debug', 'ah');

  // Check if debug binary exists (not a robust check, but works for dev)
  try {
    require('fs').accessSync(debugBinary);
    return debugBinary;
  } catch {
    // Fall back to system PATH
    return 'ah';
  }
}

/**
 * Find an available port for the webui server.
 */
async function findAvailablePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (address && typeof address === 'object') {
        const port = address.port;
        server.close(() => resolve(port));
      } else {
        server.close(() => reject(new Error('Failed to get port')));
      }
    });
    server.on('error', reject);
  });
}

/**
 * Wait for the webui server to be ready by polling the health endpoint.
 */
async function waitForServer(port: number, timeoutMs: number = 30000): Promise<void> {
  const startTime = Date.now();
  const pollInterval = 100; // ms

  while (Date.now() - startTime < timeoutMs) {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/api/health`);
      if (response.ok) {
        return;
      }
    } catch {
      // Server not ready yet, continue polling
    }
    await new Promise(resolve => setTimeout(resolve, pollInterval));
  }

  throw new Error(`WebUI server failed to start within ${timeoutMs}ms`);
}

/**
 * Start the `ah webui` subprocess.
 * Returns the URL to load in the BrowserWindow.
 */
export async function startAhWebui(): Promise<string> {
  // If already running, return the existing URL
  if (ahProcess && webuiPort) {
    return `http://127.0.0.1:${webuiPort}`;
  }

  const ahBinary = getAhBinaryPath();
  const port = await findAvailablePort();

  console.log(`[ah-webui] Starting subprocess: ${ahBinary} webui --port ${port}`);

  ahProcess = spawn(ahBinary, ['webui', '--port', String(port), '--host', '127.0.0.1'], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      ...process.env,
      // Ensure we use embedded webui assets
      AH_WEBUI_DIR: undefined,
    },
  });

  // Log subprocess output
  ahProcess.stdout?.on('data', (data: Buffer) => {
    console.log(`[ah-webui stdout] ${data.toString().trim()}`);
  });

  ahProcess.stderr?.on('data', (data: Buffer) => {
    console.error(`[ah-webui stderr] ${data.toString().trim()}`);
  });

  ahProcess.on('error', error => {
    console.error('[ah-webui] Failed to start subprocess:', error);
    ahProcess = null;
    webuiPort = null;
  });

  ahProcess.on('exit', (code, signal) => {
    console.log(`[ah-webui] Subprocess exited with code ${code}, signal ${signal}`);
    ahProcess = null;
    webuiPort = null;
  });

  // Wait for server to be ready
  await waitForServer(port);

  webuiPort = port;
  const url = `http://127.0.0.1:${port}`;
  console.log(`[ah-webui] Server ready at ${url}`);

  return url;
}

/**
 * Stop the `ah webui` subprocess.
 */
export function stopAhWebui(): void {
  if (ahProcess) {
    console.log('[ah-webui] Stopping subprocess...');

    // Send SIGTERM for graceful shutdown
    ahProcess.kill('SIGTERM');

    // Force kill after timeout
    const killTimeout = setTimeout(() => {
      if (ahProcess) {
        console.log('[ah-webui] Force killing subprocess...');
        ahProcess.kill('SIGKILL');
      }
    }, 5000);

    ahProcess.on('exit', () => {
      clearTimeout(killTimeout);
    });

    ahProcess = null;
    webuiPort = null;
  }
}

/**
 * Get the current webui URL if the subprocess is running.
 */
export function getWebuiUrl(): string | null {
  if (webuiPort) {
    return `http://127.0.0.1:${webuiPort}`;
  }
  return null;
}

/**
 * Check if the subprocess is running.
 */
export function isRunning(): boolean {
  return ahProcess !== null && !ahProcess.killed;
}

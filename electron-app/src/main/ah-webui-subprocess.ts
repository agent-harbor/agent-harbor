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
import { getWebuiConfig, DEFAULT_WEBUI_CONFIG } from './config';

// Subprocess state
let ahProcess: ChildProcess | null = null;
let webuiPort: number | null = null;

// Auto-restart state
// Per the spec (Agent-Harbor-GUI.md):
// - If crash occurs within 10 seconds of start: show error, don't auto-restart
// - If crash occurs after stable operation (>10s): auto-restart with exponential backoff
// - Maximum restart attempts (configurable) before showing persistent error
const STABILITY_THRESHOLD_MS = 10000; // 10 seconds - time to consider server "stable"
const INITIAL_BACKOFF_MS = 1000; // Start with 1 second backoff

// Configuration is read dynamically from electron-store via getWebuiConfig()
// These helper functions abstract away the config access for cleaner code
function getMaxRestartAttempts(): number {
  try {
    return getWebuiConfig().maxRestartAttempts;
  } catch {
    // Fallback if store is not available (e.g., in automation mode)
    return DEFAULT_WEBUI_CONFIG.maxRestartAttempts;
  }
}

function getRestartOnCrash(): boolean {
  try {
    return getWebuiConfig().restartOnCrash;
  } catch {
    // Fallback if store is not available
    return DEFAULT_WEBUI_CONFIG.restartOnCrash;
  }
}

function getStartupTimeout(): number {
  try {
    return getWebuiConfig().startupTimeout;
  } catch {
    // Fallback if store is not available
    return DEFAULT_WEBUI_CONFIG.startupTimeout;
  }
}

function getConfiguredPort(): number | null {
  try {
    return getWebuiConfig().port;
  } catch {
    // Fallback if store is not available
    return DEFAULT_WEBUI_CONFIG.port;
  }
}

let lastStartTime: number | null = null;
let restartCount = 0;
let currentBackoffMs = INITIAL_BACKOFF_MS;
let isIntentionallyStopping = false;
let restartTimerId: ReturnType<typeof setTimeout> | null = null;

/**
 * WebUI status types for IPC communication.
 * Prepared for M2 IPC integration.
 */
export type WebuiStatus = 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';

export interface WebuiStatusUpdate {
  status: WebuiStatus;
  port?: number;
  error?: string;
  restartAttempt?: number;
  maxRestartAttempts?: number;
}

// Event emitter for status updates (to be used by IPC in M2)
type StatusListener = (update: WebuiStatusUpdate) => void;
const statusListeners: StatusListener[] = [];

/**
 * Register a listener for webui status updates.
 * This will be used by the IPC module in M2 to relay status to the renderer.
 */
export function onStatusUpdate(listener: StatusListener): () => void {
  statusListeners.push(listener);
  return () => {
    const index = statusListeners.indexOf(listener);
    if (index > -1) {
      statusListeners.splice(index, 1);
    }
  };
}

/**
 * Emit a status update to all listeners.
 */
function emitStatusUpdate(update: WebuiStatusUpdate): void {
  console.log(`[ah-webui] Status update: ${JSON.stringify(update)}`);
  for (const listener of statusListeners) {
    try {
      listener(update);
    } catch (error) {
      console.error('[ah-webui] Error in status listener:', error);
    }
  }
}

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
 *
 * @param isRestart - Internal flag to indicate this is a restart attempt
 */
export async function startAhWebui(isRestart: boolean = false): Promise<string> {
  // If already running, return the existing URL
  if (ahProcess && webuiPort) {
    return `http://127.0.0.1:${webuiPort}`;
  }

  // Clear intentional stop flag when explicitly starting
  if (!isRestart) {
    isIntentionallyStopping = false;
  }

  const ahBinary = getAhBinaryPath();

  // Use configured port if set, otherwise find an available port
  const configuredPort = getConfiguredPort();
  const port = configuredPort !== null ? configuredPort : await findAvailablePort();

  console.log(
    `[ah-webui] Starting subprocess: ${ahBinary} webui --port ${port}` +
      (configuredPort !== null ? ' (fixed port from config)' : ' (random port)'),
  );
  emitStatusUpdate({ status: 'starting', port });

  // Record start time for stability tracking
  lastStartTime = Date.now();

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
    emitStatusUpdate({ status: 'error', error: error.message });
  });

  ahProcess.on('exit', (code, signal) => {
    console.log(`[ah-webui] Subprocess exited with code ${code}, signal ${signal}`);
    ahProcess = null;
    webuiPort = null;

    // Handle unexpected exit (crash recovery)
    handleUnexpectedExit(code, signal);
  });

  // Wait for server to be ready, using configured timeout
  const startupTimeout = getStartupTimeout();
  await waitForServer(port, startupTimeout);

  webuiPort = port;
  const url = `http://127.0.0.1:${port}`;
  console.log(`[ah-webui] Server ready at ${url}`);

  // Reset restart state on successful start - server is now stable
  resetRestartState();
  emitStatusUpdate({ status: 'ready', port });

  return url;
}

/**
 * Handle unexpected subprocess exit (crash recovery).
 * Implements the restart policy from Agent-Harbor-GUI.md:
 * - If crash occurs within 10 seconds of start: show error, don't auto-restart
 * - If crash occurs after stable operation (>10s): auto-restart with exponential backoff
 * - Maximum restart attempts (configurable) before showing persistent error
 * - Auto-restart can be disabled via config (restartOnCrash: false)
 */
function handleUnexpectedExit(_code: number | null, _signal: NodeJS.Signals | null): void {
  // If we're intentionally stopping, don't attempt restart
  if (isIntentionallyStopping) {
    console.log('[ah-webui] Intentional stop, not attempting restart');
    emitStatusUpdate({ status: 'stopped' });
    return;
  }

  const now = Date.now();
  const uptime = lastStartTime ? now - lastStartTime : 0;

  console.log(`[ah-webui] Unexpected exit after ${uptime}ms uptime`);

  // Check if crash occurred within stability threshold
  if (uptime < STABILITY_THRESHOLD_MS) {
    // Early crash - likely a configuration or transient issue
    // Don't auto-restart, show error to user
    console.error(
      `[ah-webui] Crash within ${STABILITY_THRESHOLD_MS}ms of start (after ${uptime}ms). ` +
        'Not auto-restarting. This may indicate a configuration issue.',
    );
    emitStatusUpdate({
      status: 'error',
      error:
        `WebUI crashed within ${Math.round(uptime / 1000)}s of start. ` +
        'This may indicate a configuration or startup issue. Please check logs.',
    });
    return;
  }

  // Check if auto-restart is disabled in config
  const restartOnCrash = getRestartOnCrash();
  if (!restartOnCrash) {
    console.log('[ah-webui] Auto-restart disabled in config (restartOnCrash: false)');
    emitStatusUpdate({
      status: 'error',
      error: 'WebUI crashed unexpectedly. Auto-restart is disabled. Please restart manually.',
    });
    return;
  }

  // Server was stable before crash, attempt auto-restart with backoff
  const maxRestartAttempts = getMaxRestartAttempts();
  if (restartCount >= maxRestartAttempts) {
    console.error(
      `[ah-webui] Maximum restart attempts (${maxRestartAttempts}) reached. ` +
        'Giving up auto-restart.',
    );
    emitStatusUpdate({
      status: 'error',
      error:
        `WebUI crashed ${maxRestartAttempts} times. ` +
        'Auto-restart disabled. Please restart manually.',
      restartAttempt: restartCount,
      maxRestartAttempts: maxRestartAttempts,
    });
    return;
  }

  // Schedule restart with exponential backoff
  restartCount++;
  console.log(
    `[ah-webui] Scheduling restart attempt ${restartCount}/${maxRestartAttempts} ` +
      `in ${currentBackoffMs}ms`,
  );

  emitStatusUpdate({
    status: 'restarting',
    error: `WebUI crashed unexpectedly. Restarting in ${Math.round(currentBackoffMs / 1000)}s...`,
    restartAttempt: restartCount,
    maxRestartAttempts: maxRestartAttempts,
  });

  restartTimerId = setTimeout(() => {
    restartTimerId = null;
    restartAhWebui();
  }, currentBackoffMs);

  // Increase backoff for next attempt (exponential: 1s, 2s, 4s, ...)
  currentBackoffMs *= 2;
}

/**
 * Get the current WebUI status.
 * This is used by the IPC handler to respond to status requests from the renderer.
 *
 * @returns The current status including port if running, or error if applicable
 */
export function getWebuiStatus(): WebuiStatusUpdate {
  if (isIntentionallyStopping) {
    return { status: 'stopped' };
  }

  if (restartTimerId !== null) {
    // A restart is scheduled
    return {
      status: 'restarting',
      restartAttempt: restartCount,
      maxRestartAttempts: getMaxRestartAttempts(),
    };
  }

  if (ahProcess && !ahProcess.killed && webuiPort) {
    return { status: 'ready', port: webuiPort };
  }

  if (ahProcess && !ahProcess.killed && !webuiPort) {
    // Process is running but not ready yet
    return { status: 'starting' };
  }

  // Process is not running
  return { status: 'stopped' };
}

/**
 * Manually restart the webui subprocess.
 * This is called via IPC from the renderer when user requests a restart.
 * It resets the restart state and starts fresh.
 *
 * @returns Promise resolving to the new WebUI URL, or rejecting on error
 */
export async function requestRestartAhWebui(): Promise<string> {
  console.log('[ah-webui] Manual restart requested');

  // Stop the current process if running
  stopAhWebui();

  // Reset restart state for a fresh start
  resetRestartState();

  // Clear intentional stop flag since this is a new explicit start
  isIntentionallyStopping = false;

  // Start fresh
  return startAhWebui(false);
}

/**
 * Attempt to restart the webui subprocess.
 * Called internally after a crash when auto-restart is appropriate.
 */
async function restartAhWebui(): Promise<void> {
  const maxRestartAttempts = getMaxRestartAttempts();
  console.log(`[ah-webui] Attempting restart (attempt ${restartCount}/${maxRestartAttempts})`);

  try {
    await startAhWebui(true);
    console.log('[ah-webui] Restart successful');
  } catch (error) {
    console.error('[ah-webui] Restart failed:', error);
    emitStatusUpdate({
      status: 'error',
      error: `Restart failed: ${error instanceof Error ? error.message : String(error)}`,
      restartAttempt: restartCount,
      maxRestartAttempts: maxRestartAttempts,
    });
  }
}

/**
 * Reset the restart state after stable operation.
 * Called when the server has been running successfully.
 */
export function resetRestartState(): void {
  restartCount = 0;
  currentBackoffMs = INITIAL_BACKOFF_MS;
  console.log('[ah-webui] Restart state reset');
}

/**
 * Stop the `ah webui` subprocess.
 * This is an intentional stop, so auto-restart will be disabled.
 */
export function stopAhWebui(): void {
  // Cancel any pending restart
  if (restartTimerId) {
    clearTimeout(restartTimerId);
    restartTimerId = null;
    console.log('[ah-webui] Cancelled pending restart');
  }

  // Mark as intentional stop to prevent auto-restart
  isIntentionallyStopping = true;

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

  emitStatusUpdate({ status: 'stopped' });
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

// ============================================================================
// Test Utilities
// ============================================================================
// These are exported for unit testing purposes only.
// They allow tests to access internal state and simulate various scenarios.

/**
 * Internal state for testing purposes.
 * DO NOT use in production code.
 */
export const __testUtils = {
  /** Get the current restart count */
  getRestartCount: () => restartCount,

  /** Get the current backoff in milliseconds */
  getCurrentBackoffMs: () => currentBackoffMs,

  /** Get the last start time */
  getLastStartTime: () => lastStartTime,

  /** Check if intentionally stopping */
  isIntentionallyStopping: () => isIntentionallyStopping,

  /** Get stability threshold constant */
  getStabilityThresholdMs: () => STABILITY_THRESHOLD_MS,

  /** Get max restart attempts from config (or default) */
  getMaxRestartAttempts: () => getMaxRestartAttempts(),

  /** Get restart on crash setting from config (or default) */
  getRestartOnCrash: () => getRestartOnCrash(),

  /** Get startup timeout from config (or default) */
  getStartupTimeout: () => getStartupTimeout(),

  /** Get configured port from config (or null for random) */
  getConfiguredPort: () => getConfiguredPort(),

  /** Get initial backoff constant */
  getInitialBackoffMs: () => INITIAL_BACKOFF_MS,

  /** Set last start time (for simulating different uptimes) */
  setLastStartTime: (time: number | null) => {
    lastStartTime = time;
  },

  /** Set restart count (for testing max attempts) */
  setRestartCount: (count: number) => {
    restartCount = count;
  },

  /** Set current backoff (for testing backoff timing) */
  setCurrentBackoffMs: (ms: number) => {
    currentBackoffMs = ms;
  },

  /** Set intentional stopping flag */
  setIsIntentionallyStopping: (value: boolean) => {
    isIntentionallyStopping = value;
  },

  /** Get pending restart timer ID (to check if restart is scheduled) */
  getRestartTimerId: () => restartTimerId,

  /** Cancel pending restart timer */
  cancelPendingRestart: () => {
    if (restartTimerId) {
      clearTimeout(restartTimerId);
      restartTimerId = null;
    }
  },

  /** Reset all internal state (for test cleanup) */
  resetAllState: () => {
    ahProcess = null;
    webuiPort = null;
    lastStartTime = null;
    restartCount = 0;
    currentBackoffMs = INITIAL_BACKOFF_MS;
    isIntentionallyStopping = false;
    if (restartTimerId) {
      clearTimeout(restartTimerId);
      restartTimerId = null;
    }
    // Clear status listeners
    statusListeners.length = 0;
  },

  /** Simulate an unexpected exit for testing crash recovery logic */
  simulateUnexpectedExit: (_code: number | null, _signal: NodeJS.Signals | null) => {
    // This calls the internal handleUnexpectedExit function
    // by manually invoking the logic without an actual process
    ahProcess = null;
    webuiPort = null;

    // Import the handler logic inline (can't directly call handleUnexpectedExit
    // since it's not exported, but we can test via the public API)
    // For unit tests, we need to expose this differently - see test file.
  },
};

/**
 * Expose handleUnexpectedExit for testing.
 * This allows unit tests to directly test the crash recovery logic
 * without needing to spawn actual processes.
 *
 * @internal
 */
export function __testHandleUnexpectedExit(
  _code: number | null,
  _signal: NodeJS.Signals | null,
): void {
  // Clear process state first (simulating the process has exited)
  ahProcess = null;
  webuiPort = null;

  // If we're intentionally stopping, don't attempt restart
  if (isIntentionallyStopping) {
    console.log('[ah-webui] Intentional stop, not attempting restart');
    emitStatusUpdate({ status: 'stopped' });
    return;
  }

  const now = Date.now();
  const uptime = lastStartTime ? now - lastStartTime : 0;

  console.log(`[ah-webui] Unexpected exit after ${uptime}ms uptime`);

  // Check if crash occurred within stability threshold
  if (uptime < STABILITY_THRESHOLD_MS) {
    // Early crash - likely a configuration or transient issue
    // Don't auto-restart, show error to user
    console.error(
      `[ah-webui] Crash within ${STABILITY_THRESHOLD_MS}ms of start (after ${uptime}ms). ` +
        'Not auto-restarting. This may indicate a configuration issue.',
    );
    emitStatusUpdate({
      status: 'error',
      error:
        `WebUI crashed within ${Math.round(uptime / 1000)}s of start. ` +
        'This may indicate a configuration or startup issue. Please check logs.',
    });
    return;
  }

  // Check if auto-restart is disabled in config
  const restartOnCrash = getRestartOnCrash();
  if (!restartOnCrash) {
    console.log('[ah-webui] Auto-restart disabled in config (restartOnCrash: false)');
    emitStatusUpdate({
      status: 'error',
      error: 'WebUI crashed unexpectedly. Auto-restart is disabled. Please restart manually.',
    });
    return;
  }

  // Server was stable before crash, attempt auto-restart with backoff
  const maxRestartAttempts = getMaxRestartAttempts();
  if (restartCount >= maxRestartAttempts) {
    console.error(
      `[ah-webui] Maximum restart attempts (${maxRestartAttempts}) reached. ` +
        'Giving up auto-restart.',
    );
    emitStatusUpdate({
      status: 'error',
      error:
        `WebUI crashed ${maxRestartAttempts} times. ` +
        'Auto-restart disabled. Please restart manually.',
      restartAttempt: restartCount,
      maxRestartAttempts: maxRestartAttempts,
    });
    return;
  }

  // Schedule restart with exponential backoff
  restartCount++;
  console.log(
    `[ah-webui] Scheduling restart attempt ${restartCount}/${maxRestartAttempts} ` +
      `in ${currentBackoffMs}ms`,
  );

  emitStatusUpdate({
    status: 'restarting',
    error: `WebUI crashed unexpectedly. Restarting in ${Math.round(currentBackoffMs / 1000)}s...`,
    restartAttempt: restartCount,
    maxRestartAttempts: maxRestartAttempts,
  });

  restartTimerId = setTimeout(() => {
    restartTimerId = null;
    restartAhWebui();
  }, currentBackoffMs);

  // Increase backoff for next attempt (exponential: 1s, 2s, 4s, ...)
  currentBackoffMs *= 2;
}

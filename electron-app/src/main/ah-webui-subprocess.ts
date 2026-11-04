/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Manages the `ah webui` subprocess that serves the WebUI for the Electron app.
 *
 * This module implements process sharing via a PID file mechanism:
 *
 * 1. On startup, check if `ah webui` is already running by reading the PID file
 * 2. If running (PID file exists, process alive, health check passes), reuse it
 * 3. If not running, spawn a new `ah webui` process
 * 4. The `ah webui` process handles port discovery and writes the PID file
 * 5. On shutdown, only terminate the process if we spawned it
 *
 * PID file locations:
 * - macOS: ~/Library/Application Support/agent-harbor/webui.pid
 * - Linux: ~/.local/share/agent-harbor/webui.pid
 * - Windows: %APPDATA%/agent-harbor/webui.pid
 */

import { spawn, ChildProcess, execSync } from 'child_process';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { app } from 'electron';
import { promises as fs, existsSync } from 'fs';
import { getWebuiConfig, DEFAULT_WEBUI_CONFIG } from './config';

// ESM-compatible __dirname equivalent
const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

// =============================================================================
// PID File Types and Path Resolution
// =============================================================================

/**
 * PID file contents structure (matches Rust PidFileContents).
 */
interface PidFileContents {
  pid: number;
  port: number;
  host: string;
  started_at: string;
}

/**
 * The Electron shell attaches a privileged preload to the WebUI window, so a
 * reused PID file must never point at an arbitrary network origin. The `ah
 * webui` subprocess is spawned on 127.0.0.1, and existing reusable servers are
 * only trusted when they report an equivalent loopback host.
 */
function isAllowedWebuiHost(host: string): boolean {
  const normalized = host.trim().toLowerCase();
  return normalized === '127.0.0.1' || normalized === 'localhost' || normalized === '::1';
}

function isAllowedWebuiPort(port: number): boolean {
  return Number.isInteger(port) && port > 0 && port <= 65535;
}

function webuiBaseUrl(host: string, port: number): string {
  const trimmed = host.trim();
  const hostForUrl = trimmed.includes(':') && !trimmed.startsWith('[') ? `[${trimmed}]` : trimmed;
  return `http://${hostForUrl}:${port}`;
}

/**
 * Get the platform-specific path for the PID file.
 * Must match the path used by `ah webui` in Rust.
 */
function getPidFilePath(): string {
  const platform = process.platform;

  // AH_HOME relocates the daemon's state, its server.pid among it, and the
  // daemon writes the webui.pid shim beside server.pid
  // (crates/ah-cli/src/daemon/runtime.rs `resolve_configured_webui_shim_path`;
  // specs/Auto-Daemonization.md § "PID file"). The GUI's userData path
  // follows AH_HOME too (index.ts), so the shim is looked for there as well.
  if (process.env.AH_HOME) {
    return join(process.env.AH_HOME, 'webui.pid');
  }

  if (platform === 'darwin') {
    // macOS: ~/Library/Application Support/agent-harbor/webui.pid
    const home = process.env.HOME || '/tmp';
    return join(home, 'Library', 'Application Support', 'agent-harbor', 'webui.pid');
  } else if (platform === 'linux') {
    // Linux: ~/.local/share/agent-harbor/webui.pid
    const dataDir =
      process.env.XDG_DATA_HOME || join(process.env.HOME || '/tmp', '.local', 'share');
    return join(dataDir, 'agent-harbor', 'webui.pid');
  } else if (platform === 'win32') {
    // Windows: %APPDATA%/agent-harbor/webui.pid
    const appData = process.env.APPDATA || 'C:\\Users\\Default\\AppData\\Roaming';
    return join(appData, 'agent-harbor', 'webui.pid');
  } else {
    // Fallback
    return join(process.env.HOME || '/tmp', '.agent-harbor', 'webui.pid');
  }
}

/**
 * Read and parse the PID file if it exists.
 */
async function readPidFile(): Promise<PidFileContents | null> {
  const pidFilePath = getPidFilePath();

  try {
    const contents = await fs.readFile(pidFilePath, 'utf-8');
    const parsed = JSON.parse(contents) as PidFileContents;

    // Validate required fields
    if (
      typeof parsed.pid !== 'number' ||
      typeof parsed.port !== 'number' ||
      typeof parsed.host !== 'string'
    ) {
      console.warn('[ah-webui] PID file has invalid format, ignoring');
      return null;
    }

    if (!isAllowedWebuiPort(parsed.port)) {
      console.warn('[ah-webui] PID file has invalid port, ignoring');
      return null;
    }

    if (!isAllowedWebuiHost(parsed.host)) {
      console.warn('[ah-webui] PID file host is not loopback, ignoring');
      return null;
    }

    return parsed;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
      // File doesn't exist, that's expected
      return null;
    }
    console.warn('[ah-webui] Failed to read PID file:', error);
    return null;
  }
}

/**
 * Check if a process with the given PID is running.
 */
function isProcessRunning(pid: number): boolean {
  try {
    // On Unix, sending signal 0 checks if process exists
    // On Windows, we use tasklist
    if (process.platform === 'win32') {
      const output = execSync(`tasklist /FI "PID eq ${pid}" /NH`, { encoding: 'utf-8' });
      return output.includes(pid.toString());
    } else {
      process.kill(pid, 0);
      return true;
    }
  } catch {
    return false;
  }
}

/**
 * Check if the server at the given host:port is responding to health checks.
 */
async function checkServerHealth(host: string, port: number): Promise<boolean> {
  if (!isAllowedWebuiHost(host) || !isAllowedWebuiPort(port)) {
    return false;
  }

  try {
    const response = await fetch(`${webuiBaseUrl(host, port)}/api/v1/healthz`);
    return response.ok;
  } catch {
    return false;
  }
}

// =============================================================================
// Subprocess State
// =============================================================================

// The subprocess we spawned (null if we're reusing an existing server)
let ahProcess: ChildProcess | null = null;

// Port of the WebUI server (whether we spawned it or reused it)
let webuiPort: number | null = null;

// Host of the WebUI server
let webuiHost: string = '127.0.0.1';

// Whether we spawned the process (vs reusing an existing one)
let weSpawnedProcess = false;

// =============================================================================
// Auto-restart State
// =============================================================================

// Per the spec (Agent-Harbor-GUI.md):
// - If crash occurs within 10 seconds of start: show error, don't auto-restart
// - If crash occurs after stable operation (>10s): auto-restart with exponential backoff
// - Maximum restart attempts (configurable) before showing persistent error
const STABILITY_THRESHOLD_MS = 10000; // 10 seconds - time to consider server "stable"
const INITIAL_BACKOFF_MS = 1000; // Start with 1 second backoff

// Configuration is read dynamically from electron-store via getWebuiConfig()
function getMaxRestartAttempts(): number {
  try {
    return getWebuiConfig().maxRestartAttempts;
  } catch {
    return DEFAULT_WEBUI_CONFIG.maxRestartAttempts;
  }
}

function getRestartOnCrash(): boolean {
  try {
    return getWebuiConfig().restartOnCrash;
  } catch {
    return DEFAULT_WEBUI_CONFIG.restartOnCrash;
  }
}

function getStartupTimeout(): number {
  try {
    return getWebuiConfig().startupTimeout;
  } catch {
    return DEFAULT_WEBUI_CONFIG.startupTimeout;
  }
}

let lastStartTime: number | null = null;
let restartCount = 0;
let currentBackoffMs = INITIAL_BACKOFF_MS;
let isIntentionallyStopping = false;
let restartTimerId: ReturnType<typeof setTimeout> | null = null;

// =============================================================================
// Status Types and Events
// =============================================================================

export type WebuiStatus = 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';

export interface WebuiStatusUpdate {
  status: WebuiStatus;
  port?: number;
  error?: string;
  restartAttempt?: number;
  maxRestartAttempts?: number;
}

type StatusListener = (update: WebuiStatusUpdate) => void;
const statusListeners: StatusListener[] = [];

export function onStatusUpdate(listener: StatusListener): () => void {
  statusListeners.push(listener);
  return () => {
    const index = statusListeners.indexOf(listener);
    if (index > -1) {
      statusListeners.splice(index, 1);
    }
  };
}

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

// =============================================================================
// Binary Resolution
// =============================================================================

/**
 * Resolve the path to the `ah` CLI binary.
 *
 * Resolution order:
 * 1. Packaged app: `resources/cli/ah` (production — each DMG is single-arch)
 * 2. AH_BINARY env var: explicit override for testing
 * 3. Dev bundle simulation: `dist-electron/cli/ah` (mirrors production layout)
 * 4. Cargo target: `target/debug/ah` or `target/release/ah`
 * 5. PATH fallback: assume `ah` is in system PATH
 */
export function getAhBinaryPath(): string {
  const binaryName = process.platform === 'win32' ? 'ah.exe' : 'ah';

  // 1. In packaged app, binaries are in resources/cli/
  if (app.isPackaged) {
    const resourcesPath = process.resourcesPath;
    return join(resourcesPath, 'cli', binaryName);
  }

  // 2. Check if AH_BINARY environment variable is set (explicit override)
  if (process.env.AH_BINARY) {
    return process.env.AH_BINARY;
  }

  // 3. Development bundle simulation: check dist-electron/cli/ (mirrors production layout)
  // This allows testing the same code path as production without packaging
  // __dirname is dist-electron/, so cli/ is at __dirname/cli/
  const devBundleBinary = join(__dirname, 'cli', binaryName);
  if (existsSync(devBundleBinary)) {
    console.log(`[ah-webui] Using dev bundle binary: ${devBundleBinary}`);
    return devBundleBinary;
  }

  // 4. Cargo target directory (development). Honor CARGO_TARGET_DIR, which the
  // devshell relocates out of the worktree; fall back to the in-tree target.
  const targetDir =
    process.env['CARGO_TARGET_DIR'] ?? join(__dirname, '..', '..', '..', '..', 'target');
  const releaseBinary = join(targetDir, 'release', 'ah');
  const debugBinary = join(targetDir, 'debug', 'ah');

  // Prefer release build if available
  if (existsSync(releaseBinary)) {
    return releaseBinary;
  }

  if (existsSync(debugBinary)) {
    return debugBinary;
  }

  // 5. Fall back to PATH
  return 'ah';
}

// =============================================================================
// Server Discovery and Startup
// =============================================================================

/**
 * Wait for the PID file to appear and contain valid data.
 */
async function waitForPidFile(timeoutMs: number): Promise<PidFileContents | null> {
  const startTime = Date.now();
  const pollInterval = 50; // ms

  while (Date.now() - startTime < timeoutMs) {
    const pidFile = await readPidFile();
    if (pidFile) {
      return pidFile;
    }
    await new Promise(resolve => setTimeout(resolve, pollInterval));
  }

  return null;
}

/**
 * Wait for the server to be healthy.
 */
async function waitForServerHealth(
  host: string,
  port: number,
  timeoutMs: number,
): Promise<boolean> {
  const startTime = Date.now();
  const pollInterval = 100; // ms

  while (Date.now() - startTime < timeoutMs) {
    if (await checkServerHealth(host, port)) {
      return true;
    }
    await new Promise(resolve => setTimeout(resolve, pollInterval));
  }

  return false;
}

/**
 * Check if an existing `ah webui` server is running and healthy.
 * Returns the port if healthy, null otherwise.
 */
async function findExistingServer(): Promise<{ port: number; host: string } | null> {
  const pidFile = await readPidFile();
  if (!pidFile) {
    console.log('[ah-webui] No PID file found');
    return null;
  }

  console.log(`[ah-webui] Found PID file: pid=${pidFile.pid}, port=${pidFile.port}`);

  // Check if process is still running
  if (!isProcessRunning(pidFile.pid)) {
    // Note: We intentionally don't delete the stale PID file here to avoid races.
    // If multiple clients detect a stale file simultaneously and try to delete it,
    // they could interfere with each other or with a new server that's starting up.
    // Instead, we let the new server overwrite the file atomically when it starts.
    console.log('[ah-webui] Process from PID file is not running (stale PID file)');
    return null;
  }

  // Check if server is healthy
  if (!(await checkServerHealth(pidFile.host, pidFile.port))) {
    console.log('[ah-webui] Process is running but not responding to health checks');
    return null;
  }

  console.log(`[ah-webui] Found healthy existing server at ${pidFile.host}:${pidFile.port}`);
  return { port: pidFile.port, host: pidFile.host };
}

/**
 * Start the `ah webui` subprocess or reuse an existing one.
 * Returns the URL to load in the BrowserWindow.
 */
export async function startAhWebui(isRestart: boolean = false): Promise<string> {
  // If already running/connected, return existing URL
  if (webuiPort) {
    return webuiBaseUrl(webuiHost, webuiPort);
  }

  // Clear intentional stop flag when explicitly starting
  if (!isRestart) {
    isIntentionallyStopping = false;
  }

  emitStatusUpdate({ status: 'starting' });

  // First, check if there's an existing healthy server
  const existingServer = await findExistingServer();
  if (existingServer) {
    webuiPort = existingServer.port;
    webuiHost = existingServer.host;
    weSpawnedProcess = false;
    ahProcess = null;

    const url = webuiBaseUrl(webuiHost, webuiPort);
    console.log(`[ah-webui] Reusing existing server at ${url}`);

    resetRestartState();
    emitStatusUpdate({ status: 'ready', port: webuiPort });
    return url;
  }

  // No existing server, spawn a new one
  const ahBinary = getAhBinaryPath();

  console.log(`[ah-webui] Starting subprocess: ${ahBinary} webui`);

  // Record start time for stability tracking
  lastStartTime = Date.now();
  weSpawnedProcess = true;

  // Build the environment for the subprocess.
  // In packaged app, the ah binary serves from its compile-time embedded
  // webui assets (via rust-embed), so we do NOT set AH_WEBUI_DIR.
  // In dev mode, AH_WEBUI_DIR can be set externally to point at a local
  // webui build for live-reload workflows.
  const env = { ...process.env };
  if (app.isPackaged) {
    delete env.AH_WEBUI_DIR;
  }

  // Spawn without --port flag; ah webui will find a port and write PID file
  ahProcess = spawn(ahBinary, ['webui', '--host', '127.0.0.1'], {
    stdio: ['ignore', 'pipe', 'pipe'],
    env,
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
    weSpawnedProcess = false;
    emitStatusUpdate({ status: 'error', error: error.message });
  });

  ahProcess.on('exit', (code, signal) => {
    console.log(`[ah-webui] Subprocess exited with code ${code}, signal ${signal}`);
    ahProcess = null;
    webuiPort = null;

    // Only handle unexpected exit if we spawned the process
    if (weSpawnedProcess) {
      handleUnexpectedExit(code, signal);
    }
  });

  // Wait for PID file to appear
  const startupTimeout = getStartupTimeout();
  const pidFile = await waitForPidFile(startupTimeout);

  if (!pidFile) {
    throw new Error(`WebUI server failed to create PID file within ${startupTimeout}ms`);
  }

  // Verify health
  if (!(await waitForServerHealth(pidFile.host, pidFile.port, 5000))) {
    throw new Error('WebUI server created PID file but is not responding to health checks');
  }

  webuiPort = pidFile.port;
  webuiHost = pidFile.host;

  const url = webuiBaseUrl(webuiHost, webuiPort);
  console.log(`[ah-webui] Server ready at ${url}`);

  resetRestartState();
  emitStatusUpdate({ status: 'ready', port: webuiPort });

  return url;
}

// =============================================================================
// Crash Recovery
// =============================================================================

function handleUnexpectedExit(_code: number | null, _signal: NodeJS.Signals | null): void {
  if (isIntentionallyStopping) {
    console.log('[ah-webui] Intentional stop, not attempting restart');
    emitStatusUpdate({ status: 'stopped' });
    return;
  }

  const now = Date.now();
  const uptime = lastStartTime ? now - lastStartTime : 0;

  console.log(`[ah-webui] Unexpected exit after ${uptime}ms uptime`);

  if (uptime < STABILITY_THRESHOLD_MS) {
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

  const restartOnCrash = getRestartOnCrash();
  if (!restartOnCrash) {
    console.log('[ah-webui] Auto-restart disabled in config (restartOnCrash: false)');
    emitStatusUpdate({
      status: 'error',
      error: 'WebUI crashed unexpectedly. Auto-restart is disabled. Please restart manually.',
    });
    return;
  }

  const maxRestartAttempts = getMaxRestartAttempts();
  if (restartCount >= maxRestartAttempts) {
    console.error(
      `[ah-webui] Maximum restart attempts (${maxRestartAttempts}) reached. Giving up auto-restart.`,
    );
    emitStatusUpdate({
      status: 'error',
      error: `WebUI crashed ${maxRestartAttempts} times. Auto-restart disabled. Please restart manually.`,
      restartAttempt: restartCount,
      maxRestartAttempts: maxRestartAttempts,
    });
    return;
  }

  restartCount++;
  console.log(
    `[ah-webui] Scheduling restart attempt ${restartCount}/${maxRestartAttempts} in ${currentBackoffMs}ms`,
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

  currentBackoffMs *= 2;
}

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

// =============================================================================
// Public API
// =============================================================================

export function getWebuiStatus(): WebuiStatusUpdate {
  if (isIntentionallyStopping) {
    return { status: 'stopped' };
  }

  if (restartTimerId !== null) {
    return {
      status: 'restarting',
      restartAttempt: restartCount,
      maxRestartAttempts: getMaxRestartAttempts(),
    };
  }

  if (webuiPort) {
    // We have a port, either from spawned process or reused server
    if (weSpawnedProcess && ahProcess && !ahProcess.killed) {
      return { status: 'ready', port: webuiPort };
    } else if (!weSpawnedProcess) {
      // Reusing existing server
      return { status: 'ready', port: webuiPort };
    }
  }

  if (ahProcess && !ahProcess.killed && !webuiPort) {
    return { status: 'starting' };
  }

  return { status: 'stopped' };
}

export async function requestRestartAhWebui(): Promise<string> {
  console.log('[ah-webui] Manual restart requested');

  stopAhWebui();
  resetRestartState();
  isIntentionallyStopping = false;

  return startAhWebui(false);
}

export function resetRestartState(): void {
  restartCount = 0;
  currentBackoffMs = INITIAL_BACKOFF_MS;
  console.log('[ah-webui] Restart state reset');
}

export function stopAhWebui(): void {
  if (restartTimerId) {
    clearTimeout(restartTimerId);
    restartTimerId = null;
    console.log('[ah-webui] Cancelled pending restart');
  }

  isIntentionallyStopping = true;

  // Only kill if we spawned the process
  if (ahProcess && weSpawnedProcess) {
    console.log('[ah-webui] Stopping subprocess we spawned...');

    ahProcess.kill('SIGTERM');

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
  } else if (!weSpawnedProcess && webuiPort) {
    console.log('[ah-webui] Disconnecting from existing server (not killing it)');
    webuiPort = null;
  }

  weSpawnedProcess = false;
  emitStatusUpdate({ status: 'stopped' });
}

export function getWebuiUrl(): string | null {
  if (webuiPort) {
    return `http://${webuiHost}:${webuiPort}`;
  }
  return null;
}

export function isRunning(): boolean {
  // Running means we have a port (either spawned or reused)
  return webuiPort !== null;
}

// =============================================================================
// Test Utilities
// =============================================================================

export const __testUtils = {
  getRestartCount: () => restartCount,
  getCurrentBackoffMs: () => currentBackoffMs,
  getLastStartTime: () => lastStartTime,
  isIntentionallyStopping: () => isIntentionallyStopping,
  getStabilityThresholdMs: () => STABILITY_THRESHOLD_MS,
  getMaxRestartAttempts: () => getMaxRestartAttempts(),
  getRestartOnCrash: () => getRestartOnCrash(),
  getStartupTimeout: () => getStartupTimeout(),
  getInitialBackoffMs: () => INITIAL_BACKOFF_MS,
  getWeSpawnedProcess: () => weSpawnedProcess,

  setLastStartTime: (time: number | null) => {
    lastStartTime = time;
  },
  setRestartCount: (count: number) => {
    restartCount = count;
  },
  setCurrentBackoffMs: (ms: number) => {
    currentBackoffMs = ms;
  },
  setIsIntentionallyStopping: (value: boolean) => {
    isIntentionallyStopping = value;
  },
  setWeSpawnedProcess: (value: boolean) => {
    weSpawnedProcess = value;
  },
  getRestartTimerId: () => restartTimerId,

  cancelPendingRestart: () => {
    if (restartTimerId) {
      clearTimeout(restartTimerId);
      restartTimerId = null;
    }
  },

  resetAllState: () => {
    ahProcess = null;
    webuiPort = null;
    webuiHost = '127.0.0.1';
    weSpawnedProcess = false;
    lastStartTime = null;
    restartCount = 0;
    currentBackoffMs = INITIAL_BACKOFF_MS;
    isIntentionallyStopping = false;
    if (restartTimerId) {
      clearTimeout(restartTimerId);
      restartTimerId = null;
    }
    statusListeners.length = 0;
  },

  // For testing: directly set port/host (simulating found server)
  setWebuiPort: (port: number | null) => {
    webuiPort = port;
  },
  setWebuiHost: (host: string) => {
    webuiHost = host;
  },

  // Expose internal functions for testing
  getPidFilePath,
  readPidFile,
  isProcessRunning,
  checkServerHealth,
  findExistingServer,
};

export function __testHandleUnexpectedExit(
  _code: number | null,
  _signal: NodeJS.Signals | null,
): void {
  ahProcess = null;
  webuiPort = null;
  handleUnexpectedExit(_code, _signal);
}

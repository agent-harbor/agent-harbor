/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawn, type SpawnOptions } from 'node:child_process';
import { constants } from 'node:fs';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { createDaemonClient, normalizeDaemonUrl, type DaemonProbeResult } from './daemon-client.js';

export interface WebuiPidFile {
  pid: number;
  port: number;
  host: string;
  started_at: string;
}

export interface PidFilePathOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  homedir?: string;
}

export interface DiscoveryOptions {
  daemonUrl?: string;
  pidFilePath?: string;
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  homedir?: string;
  fetch?: typeof fetch;
  probeTimeoutMs?: number;
}

export interface DaemonDiscoverySuccess {
  ok: true;
  endpoint: string;
  pidFilePath: string;
  pidFile: WebuiPidFile;
  probe: DaemonProbeResult;
}

export interface DaemonDiscoveryFailure {
  ok: false;
  reason:
    | 'pid_file_missing'
    | 'pid_file_invalid'
    | 'pid_not_alive'
    | 'probe_failed'
    | 'daemon_url_invalid';
  pidFilePath: string;
  endpoint?: string;
  pidFile?: WebuiPidFile;
  error?: string;
}

export type DaemonDiscoveryResult = DaemonDiscoverySuccess | DaemonDiscoveryFailure;

export interface AutoStartOptions extends DiscoveryOptions {
  ahPath: string;
  cwd?: string;
  startupTimeoutMs?: number;
  pollIntervalMs?: number;
  spawnFn?: SpawnFunction;
}

export interface SpawnedProcess {
  pid?: number;
  unref?: () => void;
}

export type SpawnFunction = (
  command: string,
  args: string[],
  options: SpawnOptions,
) => SpawnedProcess;

export interface AutoStartEvidence {
  requestedAt: string;
  ahPath: string;
  args: string[];
  pidFilePath: string;
  spawnedPid?: number;
  discoveredPid?: number;
  discoveredHost?: string;
  discoveredPort?: number;
  connectedAt?: string;
  error?: string;
}

export interface AutoStartResult {
  evidence: AutoStartEvidence;
  discovery: DaemonDiscoveryResult;
}

const DEFAULT_STARTUP_TIMEOUT_MS = 10_000;
const DEFAULT_POLL_INTERVAL_MS = 50;

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function pidFilePathOptions(options: DiscoveryOptions): PidFilePathOptions {
  const pidOptions: PidFilePathOptions = {};
  if (options.env !== undefined) {
    pidOptions.env = options.env;
  }
  if (options.platform !== undefined) {
    pidOptions.platform = options.platform;
  }
  if (options.homedir !== undefined) {
    pidOptions.homedir = options.homedir;
  }
  return pidOptions;
}

function clientOptions(options: DiscoveryOptions): {
  fetch?: typeof fetch;
  requestTimeoutMs?: number;
} {
  const daemonClientOptions: { fetch?: typeof fetch; requestTimeoutMs?: number } = {};
  if (options.fetch !== undefined) {
    daemonClientOptions.fetch = options.fetch;
  }
  if (options.probeTimeoutMs !== undefined) {
    daemonClientOptions.requestTimeoutMs = options.probeTimeoutMs;
  }
  return daemonClientOptions;
}

function discoveryOptionsForAutoStart(
  options: AutoStartOptions,
  pidFilePath: string,
): DiscoveryOptions {
  const discoveryOptions: DiscoveryOptions = { pidFilePath };
  if (options.env !== undefined) {
    discoveryOptions.env = options.env;
  }
  if (options.platform !== undefined) {
    discoveryOptions.platform = options.platform;
  }
  if (options.homedir !== undefined) {
    discoveryOptions.homedir = options.homedir;
  }
  if (options.fetch !== undefined) {
    discoveryOptions.fetch = options.fetch;
  }
  if (options.probeTimeoutMs !== undefined) {
    discoveryOptions.probeTimeoutMs = options.probeTimeoutMs;
  }
  return discoveryOptions;
}

export function resolveWebuiPidFilePath(options: PidFilePathOptions = {}): string {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const home = options.homedir ?? os.homedir();

  if (env['AH_WEBUI_PID_FILE']) {
    return env['AH_WEBUI_PID_FILE'];
  }
  if (env['AH_HOME']) {
    return path.join(env['AH_HOME'], 'webui.pid');
  }

  if (platform === 'darwin') {
    return path.join(home, 'Library', 'Application Support', 'agent-harbor', 'webui.pid');
  }

  if (platform === 'win32') {
    const appData = env['APPDATA'] ?? path.join(home, 'AppData', 'Roaming');
    return path.join(appData, 'agent-harbor', 'webui.pid');
  }

  const dataHome = env['XDG_DATA_HOME'] ?? path.join(home, '.local', 'share');
  return path.join(dataHome, 'agent-harbor', 'webui.pid');
}

export function parseWebuiPidFile(raw: string): WebuiPidFile {
  const parsed = JSON.parse(raw) as Partial<WebuiPidFile>;
  const pid = Number(parsed.pid);
  const port = Number(parsed.port);
  const host = typeof parsed.host === 'string' && parsed.host.length > 0 ? parsed.host : '';
  const startedAt =
    typeof parsed.started_at === 'string' && parsed.started_at.length > 0 ? parsed.started_at : '';

  if (!Number.isInteger(pid) || pid <= 0) {
    throw new Error('webui.pid has an invalid pid');
  }
  if (!Number.isInteger(port) || port <= 0 || port > 65_535) {
    throw new Error('webui.pid has an invalid port');
  }
  if (!host) {
    throw new Error('webui.pid has an invalid host');
  }
  if (!startedAt) {
    throw new Error('webui.pid has an invalid started_at timestamp');
  }

  return { pid, port, host, started_at: startedAt };
}

export async function readWebuiPidFile(pidFilePath: string): Promise<WebuiPidFile | null> {
  try {
    const raw = await fs.readFile(pidFilePath, 'utf8');
    return parseWebuiPidFile(raw);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === 'ENOENT') {
      return null;
    }
    throw error;
  }
}

export function isPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) {
    return false;
  }

  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    return code === 'EPERM';
  }
}

export function endpointFromPidFile(pidFile: WebuiPidFile): string {
  return normalizeDaemonUrl(`http://${pidFile.host}:${pidFile.port}`);
}

async function fileExists(filePath: string): Promise<boolean> {
  try {
    await fs.access(filePath, constants.F_OK);
    return true;
  } catch {
    return false;
  }
}

export async function discoverDaemon(
  options: DiscoveryOptions = {},
): Promise<DaemonDiscoveryResult> {
  const pidFilePath = options.pidFilePath ?? resolveWebuiPidFilePath(pidFilePathOptions(options));

  if (options.daemonUrl?.trim()) {
    try {
      const daemonUrl = options.daemonUrl;
      const endpoint = normalizeDaemonUrl(daemonUrl);
      const parsedEndpoint = new URL(endpoint);
      const probe = await createDaemonClient(endpoint, clientOptions(options)).probe();
      return {
        ok: true,
        endpoint,
        pidFilePath,
        pidFile: {
          pid: 0,
          host: parsedEndpoint.hostname,
          port: Number(parsedEndpoint.port || (parsedEndpoint.protocol === 'https:' ? 443 : 80)),
          started_at: probe.probedAt,
        },
        probe,
      };
    } catch (error) {
      return {
        ok: false,
        reason: 'daemon_url_invalid',
        pidFilePath,
        endpoint: options.daemonUrl,
        error: errorMessage(error),
      };
    }
  }

  let pidFile: WebuiPidFile | null;
  try {
    pidFile = await readWebuiPidFile(pidFilePath);
  } catch (error) {
    return {
      ok: false,
      reason: 'pid_file_invalid',
      pidFilePath,
      error: errorMessage(error),
    };
  }

  if (!pidFile) {
    return { ok: false, reason: 'pid_file_missing', pidFilePath };
  }

  if (!isPidAlive(pidFile.pid)) {
    return { ok: false, reason: 'pid_not_alive', pidFilePath, pidFile };
  }

  const endpoint = endpointFromPidFile(pidFile);
  try {
    const probe = await createDaemonClient(endpoint, clientOptions(options)).probe();
    return { ok: true, endpoint, pidFilePath, pidFile, probe };
  } catch (error) {
    return {
      ok: false,
      reason: 'probe_failed',
      pidFilePath,
      endpoint,
      pidFile,
      error: errorMessage(error),
    };
  }
}

export async function waitForDaemonDiscovery(
  options: DiscoveryOptions,
  timeoutMs = DEFAULT_STARTUP_TIMEOUT_MS,
  pollIntervalMs = DEFAULT_POLL_INTERVAL_MS,
): Promise<DaemonDiscoveryResult> {
  const deadline = Date.now() + timeoutMs;
  let latest = await discoverDaemon(options);

  while (!latest.ok && Date.now() < deadline) {
    await new Promise(resolve => setTimeout(resolve, pollIntervalMs));
    latest = await discoverDaemon(options);
  }

  return latest;
}

export async function autoStartDaemon(options: AutoStartOptions): Promise<AutoStartResult> {
  const pidFilePath = options.pidFilePath ?? resolveWebuiPidFilePath(pidFilePathOptions(options));
  const args = ['webui', '--background'];
  const env = {
    ...process.env,
    ...options.env,
    AH_GUI_PARENT_PID: process.pid.toString(),
    AH_LOG_FORMAT: 'json',
    AH_WEBUI_PID_FILE: pidFilePath,
  };

  const evidence: AutoStartEvidence = {
    requestedAt: new Date().toISOString(),
    ahPath: options.ahPath,
    args,
    pidFilePath,
  };

  try {
    const spawnFn = options.spawnFn ?? spawn;
    const spawnOptions: SpawnOptions = {
      detached: true,
      env,
      stdio: 'ignore',
    };
    if (options.cwd) {
      spawnOptions.cwd = options.cwd;
    }

    const child = spawnFn(options.ahPath, args, spawnOptions);
    if (child.pid !== undefined) {
      evidence.spawnedPid = child.pid;
    }
    child.unref?.();

    const discovery = await waitForDaemonDiscovery(
      discoveryOptionsForAutoStart(options, pidFilePath),
      options.startupTimeoutMs ?? DEFAULT_STARTUP_TIMEOUT_MS,
      options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS,
    );
    if (discovery.ok) {
      evidence.discoveredPid = discovery.pidFile.pid;
      evidence.discoveredHost = discovery.pidFile.host;
      evidence.discoveredPort = discovery.pidFile.port;
      evidence.connectedAt = new Date().toISOString();
    } else if (await fileExists(pidFilePath)) {
      evidence.error = discovery.error ?? discovery.reason;
    } else {
      evidence.error = `PID file did not appear at ${pidFilePath}`;
    }
    return { evidence, discovery };
  } catch (error) {
    evidence.error = errorMessage(error);
    return {
      evidence,
      discovery: {
        ok: false,
        reason: 'pid_file_missing',
        pidFilePath,
        error: evidence.error,
      },
    };
  }
}

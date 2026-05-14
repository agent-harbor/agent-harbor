/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import fsSync from 'node:fs';
import fs from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';

interface WebuiPidFile {
  pid: number;
  host: string;
  port: number;
  started_at: string;
}

export interface DaemonHarness {
  child: ChildProcessWithoutNullStreams;
  pidFilePath: string;
  webuiPidFilePath: string;
  controlSockPath: string;
  baseUrl: string;
  webuiPid: WebuiPidFile;
}

export function resolveAhBinary(): string {
  const configured = process.env['AH_VSCODE_E2E_AH_BIN'];
  if (configured) {
    return configured;
  }
  return path.resolve(process.cwd(), '..', '..', 'target', 'debug', 'ah');
}

async function waitForWebuiPidFile(filePath: string, timeoutMs: number): Promise<WebuiPidFile> {
  const deadline = Date.now() + timeoutMs;
  let lastError: unknown;
  while (Date.now() < deadline) {
    try {
      const raw = await fs.readFile(filePath, 'utf8');
      const parsed = JSON.parse(raw) as WebuiPidFile;
      if (parsed.pid > 0 && parsed.port > 0 && parsed.host) {
        return parsed;
      }
    } catch (error) {
      lastError = error;
    }
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  throw new Error(`webui.pid did not become ready at ${filePath}: ${String(lastError)}`);
}

async function waitForHealth(baseUrl: string, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  let lastError: unknown;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`${baseUrl}/api/v1/healthz`);
      if (response.ok) {
        return;
      }
      lastError = new Error(`HTTP ${response.status}`);
    } catch (error) {
      lastError = error;
    }
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  throw new Error(`daemon health did not become ready at ${baseUrl}: ${String(lastError)}`);
}

function compactOutput(lines: string[]): string {
  return lines.join('').split(/\r?\n/).filter(Boolean).slice(-20).join('\n');
}

async function reserveFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      if (!address || typeof address === 'string') {
        server.close();
        reject(new Error('failed to reserve a TCP port for the daemon REST server'));
        return;
      }
      const { port } = address;
      server.close(error => {
        if (error) {
          reject(error);
          return;
        }
        resolve(port);
      });
    });
  });
}

export async function startRealDaemon(
  root: string,
  webuiPidFilePathOverride?: string,
): Promise<DaemonHarness> {
  const ah = resolveAhBinary();
  await fs.access(ah);
  await fs.mkdir(root, { recursive: true });

  const pidFilePath = path.join(root, 'daemon.pid');
  const webuiPidFilePath = webuiPidFilePathOverride ?? path.join(root, 'webui.pid');
  const controlSockPath = path.join(root, 'daemon.sock');
  await Promise.all([
    fs.rm(pidFilePath, { force: true }),
    fs.rm(webuiPidFilePath, { force: true }),
    fs.rm(controlSockPath, { force: true }),
  ]);

  const restPort = await reserveFreePort();
  const daemonEnv: NodeJS.ProcessEnv = {
    ...process.env,
    AH_SERVER_PORT: restPort.toString(),
    AH_WEBUI_PID_FILE: webuiPidFilePath,
  };
  delete daemonEnv.NODE_OPTIONS;

  const child = spawn(
    ah,
    [
      'daemon',
      'serve',
      '--idle-timeout',
      '60',
      '--pid-file',
      pidFilePath,
      '--control-sock',
      controlSockPath,
      '--rest-port',
      restPort.toString(),
      '--webui-pid-file',
      webuiPidFilePath,
      '--no-acp',
      '--no-recording',
    ],
    { env: daemonEnv },
  );
  const stdout: string[] = [];
  const stderr: string[] = [];
  const artifactDir = process.env['AH_VSCODE_E2E_ARTIFACT_DIR'];
  const stdoutLog = artifactDir
    ? fsSync.createWriteStream(path.join(artifactDir, 'daemon.stdout.log'), { flags: 'a' })
    : undefined;
  const stderrLog = artifactDir
    ? fsSync.createWriteStream(path.join(artifactDir, 'daemon.stderr.log'), { flags: 'a' })
    : undefined;
  child.stdout.on('data', chunk => {
    stdout.push(chunk.toString());
    stdoutLog?.write(chunk);
  });
  child.stderr.on('data', chunk => {
    stderr.push(chunk.toString());
    stderrLog?.write(chunk);
  });
  child.once('exit', () => {
    stdoutLog?.end();
    stderrLog?.end();
  });

  try {
    const webuiPid = await waitForWebuiPidFile(webuiPidFilePath, 5000);
    const baseUrl = `http://${webuiPid.host}:${webuiPid.port}`;
    await waitForHealth(baseUrl, 5000);
    return { child, pidFilePath, webuiPidFilePath, controlSockPath, baseUrl, webuiPid };
  } catch (error) {
    await stopDaemonPid(child.pid);
    throw new Error(
      [
        error instanceof Error ? error.message : String(error),
        `daemon exitCode=${child.exitCode ?? 'running'} signal=${child.signalCode ?? 'none'}`,
        `stdout:\n${compactOutput(stdout)}`,
        `stderr:\n${compactOutput(stderr)}`,
      ].join('\n'),
      { cause: error },
    );
  }
}

export async function stopDaemonPid(pid: number | undefined): Promise<void> {
  if (!pid || pid <= 0) {
    return;
  }
  try {
    process.kill(pid, 'SIGTERM');
  } catch {
    return;
  }

  const deadline = Date.now() + 5000;
  while (Date.now() < deadline) {
    try {
      process.kill(pid, 0);
    } catch {
      return;
    }
    await new Promise(resolve => setTimeout(resolve, 50));
  }

  try {
    process.kill(pid, 'SIGKILL');
  } catch {
    // The process exited between the final liveness probe and SIGKILL.
  }
}

export async function readWebuiPid(filePath: string): Promise<WebuiPidFile> {
  return JSON.parse(await fs.readFile(filePath, 'utf8')) as WebuiPidFile;
}

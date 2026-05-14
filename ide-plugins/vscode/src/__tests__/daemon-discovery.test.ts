/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { describe, expect, it } from 'vitest';

import {
  autoStartDaemon,
  discoverDaemon,
  endpointFromPidFile,
  isPidAlive,
  parseWebuiPidFile,
  resolveWebuiPidFilePath,
} from '../daemon-discovery.js';
import { withTestLog } from './test-log.js';

const CAPABILITIES = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

function fakeFetch(): typeof fetch {
  return (async input => {
    const url = input.toString();
    if (url.endsWith('/api/v1/healthz') || url.endsWith('/api/health')) {
      return new Response(JSON.stringify({ status: 'ok', timestamp: '2026-05-14T00:00:00Z' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    if (url.endsWith('/api/v1/platform/capabilities')) {
      return new Response(JSON.stringify(CAPABILITIES), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
  }) as typeof fetch;
}

async function writePidFile(filePath: string, pid = process.pid, port = 31_001): Promise<void> {
  await fs.mkdir(path.dirname(filePath), { recursive: true });
  await fs.writeFile(
    filePath,
    JSON.stringify({
      pid,
      port,
      host: '127.0.0.1',
      started_at: '2026-05-14T00:00:00Z',
    }),
  );
}

describe('daemon discovery', () => {
  it('unit_vscode_daemon_pid_path_resolution', () =>
    withTestLog('unit_vscode_daemon_pid_path_resolution', () => {
      expect(
        resolveWebuiPidFilePath({
          env: { AH_WEBUI_PID_FILE: '/tmp/explicit-webui.pid' },
          platform: 'linux',
          homedir: '/home/tester',
        }),
      ).toBe('/tmp/explicit-webui.pid');
      expect(
        resolveWebuiPidFilePath({
          env: { AH_HOME: '/tmp/ah-home' },
          platform: 'linux',
          homedir: '/home/tester',
        }),
      ).toBe('/tmp/ah-home/webui.pid');
      expect(
        resolveWebuiPidFilePath({
          env: { XDG_DATA_HOME: '/tmp/xdg-data' },
          platform: 'linux',
          homedir: '/home/tester',
        }),
      ).toBe('/tmp/xdg-data/agent-harbor/webui.pid');
      expect(
        resolveWebuiPidFilePath({
          env: {},
          platform: 'darwin',
          homedir: '/Users/tester',
        }),
      ).toBe('/Users/tester/Library/Application Support/agent-harbor/webui.pid');
      expect(
        resolveWebuiPidFilePath({
          env: { APPDATA: 'C:\\Users\\tester\\AppData\\Roaming' },
          platform: 'win32',
          homedir: 'C:\\Users\\tester',
        }),
      ).toContain('agent-harbor');
    }));

  it('unit_vscode_daemon_pid_file_parsing', () =>
    withTestLog('unit_vscode_daemon_pid_file_parsing', () => {
      const parsed = parseWebuiPidFile(
        JSON.stringify({
          pid: 123,
          port: 3001,
          host: '127.0.0.1',
          started_at: '2026-05-14T00:00:00Z',
        }),
      );
      expect(parsed.pid).toBe(123);
      expect(endpointFromPidFile(parsed)).toBe('http://127.0.0.1:3001');
      expect(() =>
        parseWebuiPidFile(
          JSON.stringify({
            pid: 0,
            port: 3001,
            host: '127.0.0.1',
            started_at: '2026-05-14T00:00:00Z',
          }),
        ),
      ).toThrow(/invalid pid/);
      expect(() =>
        parseWebuiPidFile(
          JSON.stringify({
            pid: 123,
            port: 70_000,
            host: '127.0.0.1',
            started_at: '2026-05-14T00:00:00Z',
          }),
        ),
      ).toThrow(/invalid port/);
    }));

  it('unit_vscode_daemon_discovery_requires_live_pid_and_real_probes', () =>
    withTestLog('unit_vscode_daemon_discovery_requires_live_pid_and_real_probes', async log => {
      const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-discovery-'));
      const pidFilePath = path.join(dir, 'webui.pid');
      await writePidFile(pidFilePath);

      const discovered = await discoverDaemon({
        pidFilePath,
        fetch: fakeFetch(),
        probeTimeoutMs: 250,
      });

      await log.append(JSON.stringify(discovered));
      expect(discovered.ok).toBe(true);
      if (discovered.ok) {
        expect(discovered.probe.health.status).toBe('ok');
        expect(discovered.probe.capabilities.mode).toBe('local');
      }
      expect(isPidAlive(process.pid)).toBe(true);
      expect(isPidAlive(0)).toBe(false);
    }));

  it('unit_vscode_daemon_discovery_reports_probe_failures', () =>
    withTestLog('unit_vscode_daemon_discovery_reports_probe_failures', async () => {
      const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-discovery-fail-'));
      const pidFilePath = path.join(dir, 'webui.pid');
      await writePidFile(pidFilePath);

      const discovered = await discoverDaemon({
        pidFilePath,
        fetch: (async () => new Response('{}', { status: 503 })) as typeof fetch,
        probeTimeoutMs: 250,
      });

      expect(discovered.ok).toBe(false);
      if (!discovered.ok) {
        expect(discovered.reason).toBe('probe_failed');
      }
    }));

  it('unit_vscode_daemon_autostart_records_spawn_and_discovered_endpoint', () =>
    withTestLog('unit_vscode_daemon_autostart_records_spawn_and_discovered_endpoint', async log => {
      const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'ah-vscode-autostart-'));
      const pidFilePath = path.join(dir, 'webui.pid');
      const spawnCalls: unknown[] = [];

      const result = await autoStartDaemon({
        ahPath: '/tmp/fake-ah',
        pidFilePath,
        fetch: fakeFetch(),
        startupTimeoutMs: 1000,
        pollIntervalMs: 10,
        spawnFn: (command, args, options) => {
          spawnCalls.push({ command, args, env: options.env });
          setTimeout(() => {
            void writePidFile(pidFilePath, process.pid, 31_002);
          }, 20);
          return { pid: 42_424, unref: () => undefined };
        },
      });

      await log.append(JSON.stringify({ result, spawnCalls }));
      expect(result.discovery.ok).toBe(true);
      expect(result.evidence.spawnedPid).toBe(42_424);
      expect(result.evidence.discoveredPid).toBe(process.pid);
      expect(result.evidence.discoveredPort).toBe(31_002);
      expect(spawnCalls).toHaveLength(1);
      expect(spawnCalls[0]).toMatchObject({
        command: '/tmp/fake-ah',
        args: ['webui', '--background'],
      });
    }));
});

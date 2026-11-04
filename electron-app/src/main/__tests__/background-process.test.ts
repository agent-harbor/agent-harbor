/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The app starts the resident Tier-1 launcher instead of creating a tray of
 * its own. `background-process.ts` imports `electron`, so it is bundled with a
 * stub in its place, and the spawn/execFile calls are captured.
 */

import { test, expect } from '@playwright/test';
import { build } from 'esbuild';
import { chmod, mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import { pathToFileURL } from 'url';

interface Call {
  file: string;
  args: string[];
  env: Record<string, string | undefined>;
  options?: Record<string, unknown>;
}

interface BackgroundProcessModule {
  ensureBackgroundProcessRunning(options: {
    ahBinary: string;
    registerAutostart: boolean;
    appBinary?: string;
    binaryPath?: string | null;
    spawnImpl?: unknown;
    execFileImpl?: unknown;
    logger?: Pick<Console, 'log' | 'warn' | 'error'>;
  }): void;
}

async function withModule<T>(
  run: (module: BackgroundProcessModule, dir: string) => Promise<T>,
): Promise<T> {
  const dir = await mkdtemp(join(tmpdir(), 'background-process-test-'));
  const electronStub = join(dir, 'electron-stub.mjs');
  // The status module (packaged apps only) also imports these; nothing here
  // reaches them, because these cases pass no status.
  await writeFile(
    electronStub,
    [
      'export const app = { isPackaged: false };',
      'export const Notification = {};',
      'export const BrowserWindow = {};',
      'export const clipboard = {};',
      'export const dialog = {};',
      'export const shell = {};',
    ].join('\n'),
  );
  const bundlePath = join(dir, 'background-process.mjs');
  await build({
    entryPoints: [join(process.cwd(), 'src/main/background-process.ts')],
    outfile: bundlePath,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: 'node20',
    logLevel: 'silent',
    plugins: [
      {
        name: 'background-process-test-mocks',
        setup(buildApi) {
          buildApi.onResolve({ filter: /^electron$/ }, () => ({ path: electronStub }));
        },
      },
    ],
  });
  try {
    const module = (await import(
      `${pathToFileURL(bundlePath).href}?t=${Date.now()}`
    )) as BackgroundProcessModule;
    return await run(module, dir);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

const quietLogger = { log: () => {}, warn: () => {}, error: () => {} };

function recorders() {
  const spawned: Call[] = [];
  const executed: Call[] = [];
  const spawnImpl = (file: string, args: string[], options: { env: Call['env'] }) => {
    spawned.push({ file, args, env: options.env, options });
    return { on: () => {}, unref: () => {} };
  };
  const execFileImpl = (
    file: string,
    args: string[],
    options: { env: Call['env'] },
    callback: (error: Error | null, stdout: string, stderr: string) => void,
  ) => {
    executed.push({ file, args, env: options.env });
    callback(null, 'ah-background install: unchanged', '');
  };
  return { spawned, executed, spawnImpl, execFileImpl };
}

test('starts ah-background detached and points it at the bundled ah', async () => {
  await withModule(async (module, dir) => {
    const binary = join(dir, 'ah-background');
    await writeFile(binary, '#!/bin/sh\n');
    await chmod(binary, 0o755);
    const { spawned, executed, spawnImpl, execFileImpl } = recorders();

    module.ensureBackgroundProcessRunning({
      ahBinary: '/Applications/Agent Harbor.app/Contents/Resources/cli/ah',
      registerAutostart: false,
      binaryPath: binary,
      spawnImpl,
      execFileImpl,
      logger: quietLogger,
    });

    expect(executed).toEqual([]);
    expect(spawned).toHaveLength(1);
    expect(spawned[0].file).toBe(binary);
    expect(spawned[0].args).toEqual([]);
    expect(spawned[0].options).toMatchObject({ detached: true, stdio: 'ignore' });
    expect(spawned[0].env.AH_BACKGROUND_AH_BIN).toBe(
      '/Applications/Agent Harbor.app/Contents/Resources/cli/ah',
    );
    expect(spawned[0].env.AH_BACKGROUND_APP_BIN).toBeUndefined();
  });
});

test('a packaged app also registers ah-background to start at login', async () => {
  await withModule(async (module, dir) => {
    const binary = join(dir, 'ah-background');
    await writeFile(binary, '#!/bin/sh\n');
    const { spawned, executed, spawnImpl, execFileImpl } = recorders();

    module.ensureBackgroundProcessRunning({
      ahBinary: 'ah',
      registerAutostart: true,
      appBinary: '/opt/Agent Harbor/agent-harbor',
      binaryPath: binary,
      spawnImpl,
      execFileImpl,
      logger: quietLogger,
    });

    expect(executed).toEqual([
      expect.objectContaining({ file: binary, args: ['install', '--binary', binary] }),
    ]);
    // Both the login registration and the running copy learn where the app
    // is, for the tray's "Open Agent Harbor".
    expect(executed[0].env.AH_BACKGROUND_APP_BIN).toBe('/opt/Agent Harbor/agent-harbor');
    expect(spawned).toHaveLength(1);
    expect(spawned[0].env.AH_BACKGROUND_APP_BIN).toBe('/opt/Agent Harbor/agent-harbor');
  });
});

test('a missing ah-background is reported, not spawned', async () => {
  await withModule(async module => {
    const warnings: string[] = [];
    const { spawned, spawnImpl, execFileImpl } = recorders();

    module.ensureBackgroundProcessRunning({
      ahBinary: 'ah',
      registerAutostart: true,
      binaryPath: '/nonexistent/ah-background',
      spawnImpl,
      execFileImpl,
      logger: { ...quietLogger, warn: (message: string) => warnings.push(message) },
    });

    expect(spawned).toEqual([]);
    expect(warnings[0]).toContain('ah-background not found');
  });
});

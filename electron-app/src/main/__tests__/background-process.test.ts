/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The app starts the resident Tier-1 launcher instead of creating a tray of
 * its own. `background-process.ts` imports `electron`, so it is bundled with a
 * stub in its place, and the spawn/execFile calls are captured. Resolution
 * tests use real files and the real getAhBinaryPath; only Electron metadata
 * and unrelated GUI preferences are stubbed to avoid changing user state.
 *
 * The AppImage cases (specs/Agent-Harbor-GUI.md § "Background Process Login
 * Start From an AppImage", rules 1 to 3) pass the AppImage runtime's
 * environment (`APPIMAGE`, `APPDIR`) explicitly instead of setting it on this
 * process; the layout and the image are real files. `execFile` stays a
 * recorder because the real call would rewrite the user's login
 * registration.
 */

import { test, expect } from '@playwright/test';
import { build } from 'esbuild';
import { chmod, mkdir, mkdtemp, rm, symlink, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import { pathToFileURL } from 'url';

interface Call {
  file: string;
  args: string[];
  env: Record<string, string | undefined>;
  options?: Record<string, unknown>;
}

interface BackgroundProcessModule {
  getAhBinaryPath(): string;
  getBackgroundProcessBinaryPath(layout?: undefined, ahBinary?: string): string | null;
  ensureBackgroundProcessRunning(options: {
    ahBinary: string;
    registerAutostart: boolean;
    appBinary?: string;
    binaryPath?: string | null;
    layout?: { isPackaged: boolean; platform: NodeJS.Platform; resourcesPath: string };
    environment?: Record<string, string | undefined>;
    spawnImpl?: unknown;
    execFileImpl?: unknown;
    logger?: Pick<Console, 'log' | 'warn' | 'error'>;
  }): void;
}

async function withModule<T>(
  run: (module: BackgroundProcessModule, dir: string) => Promise<T>,
  options: { packaged?: boolean; platform?: NodeJS.Platform } = {},
): Promise<T> {
  const dir = await mkdtemp(join(tmpdir(), 'background-process-test-'));
  const electronStub = join(dir, 'electron-stub.mjs');
  // The status module (packaged apps only) also imports these; nothing here
  // reaches them, because these cases pass no status.
  await writeFile(
    electronStub,
    [
      `export const app = { isPackaged: ${options.packaged ?? false} };`,
      'export const Notification = {};',
      'export const BrowserWindow = {};',
      'export const clipboard = {};',
      'export const dialog = {};',
      'export const shell = {};',
    ].join('\n'),
  );
  const configStub = join(dir, 'config-stub.mjs');
  await writeFile(
    configStub,
    `export const DEFAULT_WEBUI_CONFIG = {};
export const getWebuiConfig = () => DEFAULT_WEBUI_CONFIG;\n`,
  );
  const bundlePath = join(dir, 'background-process.mjs');
  await build({
    stdin: {
      contents: `export * from ${JSON.stringify(join(process.cwd(), 'src/main/background-process.ts'))};
export { getAhBinaryPath } from ${JSON.stringify(join(process.cwd(), 'src/main/ah-webui-subprocess.ts'))};`,
      resolveDir: process.cwd(),
    },
    outfile: bundlePath,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: 'node20',
    logLevel: 'silent',
    define: {
      'process.platform': JSON.stringify(options.platform ?? process.platform),
      'process.resourcesPath': JSON.stringify(join(dir, 'resources')),
      __dirname: JSON.stringify(join(dir, 'dist-electron')),
    },
    plugins: [
      {
        name: 'background-process-test-mocks',
        setup(buildApi) {
          buildApi.onResolve({ filter: /^electron$/ }, () => ({ path: electronStub }));
          buildApi.onResolve({ filter: /^\.\/config$/ }, () => ({ path: configStub }));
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

async function executable(file: string): Promise<void> {
  await mkdir(dirname(file), { recursive: true });
  await writeFile(file, '#!/bin/sh\nexit 0\n');
  await chmod(file, 0o755);
}

async function withResolutionEnvironment<T>(dir: string, run: () => Promise<T>): Promise<T> {
  const keys = ['PATH', 'CARGO_TARGET_DIR', 'AH_BINARY', 'AH_BACKGROUND_BIN'] as const;
  const previous = new Map(keys.map(key => [key, process.env[key]]));
  process.env['PATH'] = join(dir, 'profile/bin');
  process.env['CARGO_TARGET_DIR'] = join(dir, 'empty-cargo-target');
  delete process.env.AH_BINARY;
  delete process.env.AH_BACKGROUND_BIN;
  try {
    return await run();
  } finally {
    for (const key of keys) {
      const value = previous.get(key);
      if (value === undefined) Reflect.deleteProperty(process.env, key);
      else process.env[key] = value;
    }
  }
}

test('finds the Nix-installed helper alongside the real CLI PATH fallback', async () => {
  await withModule(
    async (module, dir) => {
      await withResolutionEnvironment(dir, async () => {
        const installed = join(dir, 'store/agent-harbor/bin');
        const profile = join(dir, 'profile/bin');
        await executable(join(installed, 'ah'));
        await executable(join(installed, 'ah-background'));
        await mkdir(profile, { recursive: true });
        await symlink(join(installed, 'ah'), join(profile, 'ah'));
        await symlink(join(installed, 'ah-background'), join(profile, 'ah-background'));
        expect(module.getAhBinaryPath()).toBe('ah');
        expect(module.getBackgroundProcessBinaryPath(undefined, module.getAhBinaryPath())).toBe(
          join(profile, 'ah-background'),
        );
      });
    },
    { platform: 'linux' },
  );
});

test('does not pair the first PATH CLI with another installation helper', async () => {
  await withModule(
    async (module, dir) => {
      await withResolutionEnvironment(dir, async () => {
        await executable(join(dir, 'profile/bin/ah'));
        const other = join(dir, 'other/bin');
        await executable(join(other, 'ah'));
        await executable(join(other, 'ah-background'));
        process.env['PATH'] += `:${other}`;
        expect(module.getAhBinaryPath()).toBe('ah');
        expect(
          module.getBackgroundProcessBinaryPath(undefined, module.getAhBinaryPath()),
        ).toBeNull();
      });
    },
    { platform: 'linux' },
  );
});

test('finds the helper beside an explicitly selected installed CLI', async () => {
  await withModule(
    async (module, dir) => {
      await withResolutionEnvironment(dir, async () => {
        const installed = join(dir, 'store/agent-harbor/bin');
        await executable(join(installed, 'ah'));
        await executable(join(installed, 'ah-background'));
        process.env.AH_BINARY = join(installed, 'ah');
        expect(module.getBackgroundProcessBinaryPath(undefined, module.getAhBinaryPath())).toBe(
          join(installed, 'ah-background'),
        );
        process.env.AH_BACKGROUND_BIN = join(dir, 'explicit-helper');
        expect(module.getBackgroundProcessBinaryPath(undefined, module.getAhBinaryPath())).toBe(
          process.env.AH_BACKGROUND_BIN,
        );
      });
    },
    { platform: 'linux' },
  );
});

test('packaged Linux uses the helper beside its real bundled CLI', async () => {
  await withModule(
    async (module, dir) => {
      await withResolutionEnvironment(dir, async () => {
        const cli = join(dir, 'resources/cli');
        await executable(join(cli, 'ah'));
        await executable(join(cli, 'ah-background'));
        expect(module.getAhBinaryPath()).toBe(join(cli, 'ah'));
        expect(module.getBackgroundProcessBinaryPath(undefined, module.getAhBinaryPath())).toBe(
          join(cli, 'ah-background'),
        );
      });
    },
    { platform: 'linux', packaged: true },
  );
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

/** A packaged Linux tree whose `resources/cli/ah-background` exists, and an image file. */
async function appImageFixture(dir: string, appDir: string) {
  const resourcesPath = join(appDir, 'resources');
  const launcher = join(resourcesPath, 'cli', 'ah-background');
  await executable(launcher);
  await executable(join(resourcesPath, 'cli', 'ah'));
  const image = join(dir, 'Applications', 'Agent Harbor-0.6.17.AppImage');
  await executable(image);
  return {
    image,
    launcher,
    layout: { isPackaged: true, platform: 'linux' as NodeJS.Platform, resourcesPath },
  };
}

test('an AppImage on its runtime mount registers and spawns $APPIMAGE --background-process', async () => {
  await withModule(
    async (module, dir) => {
      // The type-2 runtime's mount: /tmp/.mount_<name><random> (fact A2).
      const appDir = join(dir, '.mount_AgentHa3xK9pQ');
      const { image, launcher, layout } = await appImageFixture(dir, appDir);
      const { spawned, executed, spawnImpl, execFileImpl } = recorders();

      module.ensureBackgroundProcessRunning({
        ahBinary: join(layout.resourcesPath, 'cli', 'ah'),
        appBinary: image,
        registerAutostart: true,
        layout,
        environment: { APPIMAGE: image, APPDIR: appDir, PATH: '/usr/bin:/bin' },
        spawnImpl,
        execFileImpl,
        logger: quietLogger,
      });

      // Rule 1: the image itself is registered, by the launcher in the mount.
      expect(executed).toEqual([
        expect.objectContaining({ file: launcher, args: ['install', '--appimage', image] }),
      ]);
      // Rule 3: Tier 1 gets a mount of its own, started through the image.
      expect(spawned).toHaveLength(1);
      expect(spawned[0].file).toBe(image);
      expect(spawned[0].args).toEqual(['--background-process']);
      expect(spawned[0].options).toMatchObject({ detached: true });
      // AppImageLauncher must not ask about an image the user already runs (A13).
      expect(spawned[0].env.APPIMAGELAUNCHER_DISABLE).toBe('1');
      expect(spawned[0].env.AH_BACKGROUND_APP_BIN).toBe(image);
    },
    { platform: 'linux', packaged: true },
  );
});

test('an AppImage extracted by APPIMAGE_EXTRACT_AND_RUN also registers the image', async () => {
  await withModule(
    async (module, dir) => {
      const appDir = join(dir, 'tmp', 'appimage_extracted_0123456789abcdef0123456789abcdef');
      const { image, launcher, layout } = await appImageFixture(dir, appDir);
      const { spawned, executed, spawnImpl, execFileImpl } = recorders();

      module.ensureBackgroundProcessRunning({
        ahBinary: join(layout.resourcesPath, 'cli', 'ah'),
        registerAutostart: true,
        layout,
        environment: { APPIMAGE: image, APPDIR: appDir, APPIMAGE_EXTRACT_AND_RUN: '1' },
        spawnImpl,
        execFileImpl,
        logger: quietLogger,
      });

      expect(executed).toEqual([
        expect.objectContaining({ file: launcher, args: ['install', '--appimage', image] }),
      ]);
      // install reads APPIMAGE_EXTRACT_AND_RUN from the environment it is given.
      expect(executed[0].env.APPIMAGE_EXTRACT_AND_RUN).toBe('1');
      expect(spawned[0].file).toBe(image);
      expect(spawned[0].args).toEqual(['--background-process']);
    },
    { platform: 'linux', packaged: true },
  );
});

test('under appimage-run the extracted launcher is registered and spawned as before', async () => {
  await withModule(
    async (module, dir) => {
      // appimage-run: $XDG_CACHE_HOME/appimage-run/<sha256> (fact A6, rule 2).
      const appDir = join(dir, 'cache', 'appimage-run', 'a'.repeat(64));
      const { image, launcher, layout } = await appImageFixture(dir, appDir);
      const { spawned, executed, spawnImpl, execFileImpl } = recorders();

      module.ensureBackgroundProcessRunning({
        ahBinary: join(layout.resourcesPath, 'cli', 'ah'),
        appBinary: image,
        registerAutostart: true,
        layout,
        environment: { APPIMAGE: image, APPDIR: appDir, APPIMAGE_SILENT_INSTALL: '1' },
        spawnImpl,
        execFileImpl,
        logger: quietLogger,
      });

      expect(executed).toEqual([
        expect.objectContaining({ file: launcher, args: ['install', '--binary', launcher] }),
      ]);
      expect(spawned).toHaveLength(1);
      expect(spawned[0].file).toBe(launcher);
      expect(spawned[0].args).toEqual([]);
      expect(spawned[0].env.APPIMAGELAUNCHER_DISABLE).toBeUndefined();
    },
    { platform: 'linux', packaged: true },
  );
});

test('a .deb or .rpm, an unpackaged run and a mount-named APPDIR without APPIMAGE keep the launcher', async () => {
  await withModule(
    async (module, dir) => {
      const appDir = join(dir, '.mount_AgentHa3xK9pQ');
      const { image, launcher, layout } = await appImageFixture(dir, appDir);
      for (const [label, environment, caseLayout] of [
        ['.deb (no APPIMAGE)', { APPDIR: appDir }, layout],
        ['unpackaged', { APPIMAGE: image, APPDIR: appDir }, { ...layout, isPackaged: false }],
        [
          'extracted without APPIMAGE_EXTRACT_AND_RUN',
          { APPIMAGE: image, APPDIR: join(dir, 'appimage_extracted_00') },
          layout,
        ],
      ] as const) {
        const { spawned, executed, spawnImpl, execFileImpl } = recorders();
        module.ensureBackgroundProcessRunning({
          ahBinary: join(layout.resourcesPath, 'cli', 'ah'),
          registerAutostart: true,
          binaryPath: launcher,
          layout: caseLayout,
          environment,
          spawnImpl,
          execFileImpl,
          logger: quietLogger,
        });
        expect(executed[0]?.args, label).toEqual(['install', '--binary', launcher]);
        expect(spawned[0]?.file, label).toBe(launcher);
      }
    },
    { platform: 'linux', packaged: true },
  );
});

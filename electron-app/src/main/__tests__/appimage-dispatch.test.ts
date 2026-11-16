/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Linux dispatcher that `afterPack.cjs` installs as `agent-harbor-gui`
 * (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
 * AppImage", Option 1). An AppImage's `AppRun` always `exec`s that file, so
 * `$APPIMAGE --background-process` reaches the bundled `ah-background`
 * without starting Electron, and every other start reaches Electron unchanged.
 *
 * The real script (`build-resources/linux-dispatcher.sh`, the file afterPack
 * copies) runs under the real `/bin/sh` in a temporary layout on the real
 * filesystem. Two programs in that layout are stand-ins, and that is the only
 * substitution: `agent-harbor-gui.bin` and `resources/cli/ah-background` are
 * small shell scripts that record the arguments and environment they receive.
 * They replace the Electron ELF (which would open a window) and the helper's
 * launcher (which would start a tray). The AppImage smoke
 * (tests/linux_appimage_background_smoke.py) runs both real programs behind
 * this same script, and tests/linux_background_package_test.py runs the
 * script after the real afterPack hook against the real Electron binary.
 */

import { test, expect } from '@playwright/test';
import { execFile } from 'child_process';
import { chmod, copyFile, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'fs/promises';
import { existsSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';

const DISPATCHER = join(process.cwd(), 'build-resources', 'linux-dispatcher.sh');

interface Record {
  args: string[];
  env: { [name: string]: string };
}

/** A recorder writes its argv (NUL separated) and environment to `$RECORD_DIR/<name>`. */
function recorder(name: string): string {
  return [
    '#!/bin/sh',
    `out="$RECORD_DIR/${name}"`,
    ': > "$out.args"',
    'for arg in "$@"; do printf "%s\\0" "$arg" >> "$out.args"; done',
    'env -0 > "$out.env"',
    '',
  ].join('\n');
}

interface Layout {
  root: string;
  dispatcher: string;
  records: string;
}

async function withLayout(run: (layout: Layout) => Promise<void>): Promise<void> {
  // A space in the path, as in "/opt/Agent Harbor" of the .deb and .rpm.
  const root = await mkdtemp(join(tmpdir(), 'appimage dispatch '));
  try {
    const app = join(root, 'Agent Harbor');
    const cli = join(app, 'resources', 'cli');
    const records = join(root, 'records');
    await mkdir(cli, { recursive: true });
    await mkdir(records);
    const dispatcher = join(app, 'agent-harbor-gui');
    await copyFile(DISPATCHER, dispatcher);
    await chmod(dispatcher, 0o755);
    for (const [file, name] of [
      [join(app, 'agent-harbor-gui.bin'), 'electron'],
      [join(cli, 'ah-background'), 'helper'],
      [join(cli, 'ah'), 'ah'],
    ]) {
      await writeFile(file, recorder(name));
      await chmod(file, 0o755);
    }
    await run({ root: app, dispatcher, records });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

/** Run `program` with exactly `env` (plus PATH and RECORD_DIR) and wait for it. */
function runDispatcher(
  layout: Layout,
  program: string,
  args: string[],
  env: { [name: string]: string } = {},
): Promise<void> {
  return new Promise((resolve, reject) => {
    execFile(
      program,
      args,
      { env: { PATH: process.env['PATH'] ?? '/usr/bin:/bin', RECORD_DIR: layout.records, ...env } },
      error => (error ? reject(error) : resolve()),
    );
  });
}

async function readRecord(layout: Layout, name: string): Promise<Record | null> {
  const base = join(layout.records, name);
  if (!existsSync(`${base}.args`)) return null;
  const split = (text: string) => (text === '' ? [] : text.replace(/\0$/, '').split('\0'));
  const args = split(await readFile(`${base}.args`, 'utf8'));
  const env = Object.fromEntries(
    split(await readFile(`${base}.env`, 'utf8')).map(entry => {
      const at = entry.indexOf('=');
      return [entry.slice(0, at), entry.slice(at + 1)];
    }),
  );
  return { args, env };
}

test('--background-process first runs the bundled ah-background, not Electron', async () => {
  await withLayout(async layout => {
    const image = '/home/user/Applications/Agent Harbor-0.6.17.AppImage';
    await runDispatcher(layout, layout.dispatcher, ['--background-process', 'install', 'a b'], {
      APPIMAGE: image,
      APPIMAGELAUNCHER_DISABLE: '1',
    });

    expect(await readRecord(layout, 'electron')).toBeNull();
    const helper = await readRecord(layout, 'helper');
    expect(helper?.args).toEqual(['install', 'a b']);
    expect(helper?.env['AH_BACKGROUND_APP_BIN']).toBe(image);
    expect(helper?.env['AH_BACKGROUND_AH_BIN']).toBe(join(layout.root, 'resources', 'cli', 'ah'));
    // Only the login start needs it (A13); the app Tier 1 opens must not inherit it.
    expect(helper?.env).not.toHaveProperty('APPIMAGELAUNCHER_DISABLE');
  });
});

// Rule 3 and A15: the licence check is skipped only for the login start; the
// GUI Tier 1 opens runs it like every other start. Rule 6: the extraction
// variables stay, so the app Tier 1 opens extracts too and removes no
// directory another start runs from.
test('--background-process removes APPIMAGE_SILENT_INSTALL and keeps the extraction variables', async () => {
  await withLayout(async layout => {
    await runDispatcher(layout, layout.dispatcher, ['--background-process'], {
      APPIMAGE: '/home/user/Agent Harbor.AppImage',
      APPIMAGELAUNCHER_DISABLE: '1',
      APPIMAGE_SILENT_INSTALL: '1',
      APPIMAGE_EXTRACT_AND_RUN: '1',
      NO_CLEANUP: '1',
    });

    const helper = await readRecord(layout, 'helper');
    expect(helper?.env).not.toHaveProperty('APPIMAGE_SILENT_INSTALL');
    expect(helper?.env).not.toHaveProperty('APPIMAGELAUNCHER_DISABLE');
    expect(helper?.env['APPIMAGE_EXTRACT_AND_RUN']).toBe('1');
    expect(helper?.env['NO_CLEANUP']).toBe('1');
  });
});

// Rule 6: the runtime extracted under the private base; Tier 1 and what it
// starts get the TMPDIR they would have had back.
test('--background-process restores the outer TMPDIR', async () => {
  await withLayout(async layout => {
    const privateBase = '/home/user/.cache/agent-harbor/appimage-extract';
    // The GUI's fallback spawn: its own TMPDIR is restored.
    await runDispatcher(layout, layout.dispatcher, ['--background-process'], {
      TMPDIR: privateBase,
      AH_BACKGROUND_OUTER_TMPDIR: '/run/user/1000/outer tmp',
    });
    let helper = await readRecord(layout, 'helper');
    expect(helper?.env['TMPDIR']).toBe('/run/user/1000/outer tmp');
    expect(helper?.env).not.toHaveProperty('AH_BACKGROUND_OUTER_TMPDIR');

    // The unit: empty means "there was none", so TMPDIR is removed.
    await runDispatcher(layout, layout.dispatcher, ['--background-process'], {
      TMPDIR: privateBase,
      AH_BACKGROUND_OUTER_TMPDIR: '',
    });
    helper = await readRecord(layout, 'helper');
    expect(helper?.env).not.toHaveProperty('TMPDIR');
    expect(helper?.env).not.toHaveProperty('AH_BACKGROUND_OUTER_TMPDIR');

    // A mount start carries no marker, and TMPDIR is left alone.
    await runDispatcher(layout, layout.dispatcher, ['--background-process'], {
      TMPDIR: '/var/tmp/mine',
    });
    helper = await readRecord(layout, 'helper');
    expect(helper?.env['TMPDIR']).toBe('/var/tmp/mine');
  });
});

test('every other start reaches Electron with its arguments unchanged', async () => {
  await withLayout(async layout => {
    const args = ['--no-sandbox', 'agent-harbor://open?session=1&x=y', 'two words', ''];
    await runDispatcher(layout, layout.dispatcher, args, {
      APPIMAGE: '/tmp/Agent Harbor.AppImage',
      APPIMAGELAUNCHER_DISABLE: '1',
      APPIMAGE_SILENT_INSTALL: '1',
      TMPDIR: '/somewhere',
      AH_BACKGROUND_OUTER_TMPDIR: '/outer',
    });

    expect(await readRecord(layout, 'helper')).toBeNull();
    const electron = await readRecord(layout, 'electron');
    expect(electron?.args).toEqual(args);
    // Nothing is added to or removed from Electron's environment.
    expect(electron?.env['APPIMAGELAUNCHER_DISABLE']).toBe('1');
    expect(electron?.env['APPIMAGE_SILENT_INSTALL']).toBe('1');
    expect(electron?.env['TMPDIR']).toBe('/somewhere');
    expect(electron?.env['AH_BACKGROUND_OUTER_TMPDIR']).toBe('/outer');
    expect(electron?.env).not.toHaveProperty('AH_BACKGROUND_AH_BIN');
    expect(electron?.env).not.toHaveProperty('AH_BACKGROUND_APP_BIN');
  });
});

// electron-builder 26's AppRun puts --no-sandbox before the arguments where
// unprivileged user namespaces are restricted (spec D6, change 5), so the
// login start reaches the dispatcher as `--no-sandbox --background-process`.
test('--no-sandbox then --background-process runs ah-background without --no-sandbox', async () => {
  await withLayout(async layout => {
    const image = '/home/user/Applications/Agent Harbor-0.6.17.AppImage';
    await runDispatcher(
      layout,
      layout.dispatcher,
      ['--no-sandbox', '--background-process', 'install', 'a b', '--no-sandbox'],
      { APPIMAGE: image, APPIMAGELAUNCHER_DISABLE: '1', APPIMAGE_SILENT_INSTALL: '1' },
    );

    expect(await readRecord(layout, 'electron')).toBeNull();
    const helper = await readRecord(layout, 'helper');
    // Both leading flags go; a later --no-sandbox is the helper's argument.
    expect(helper?.args).toEqual(['install', 'a b', '--no-sandbox']);
    expect(helper?.env['AH_BACKGROUND_APP_BIN']).toBe(image);
    expect(helper?.env['AH_BACKGROUND_AH_BIN']).toBe(join(layout.root, 'resources', 'cli', 'ah'));
    expect(helper?.env).not.toHaveProperty('APPIMAGELAUNCHER_DISABLE');
    expect(helper?.env).not.toHaveProperty('APPIMAGE_SILENT_INSTALL');
  });
});

test('--no-sandbox followed by anything else reaches Electron unchanged', async () => {
  for (const args of [
    ['--no-sandbox'],
    ['--no-sandbox', 'agent-harbor://open?session=1'],
    ['--no-sandbox', '--background-processes'],
    ['--no-sandbox', ''],
    ['--no-sandbox', '--no-sandbox', '--background-process'],
  ]) {
    await withLayout(async layout => {
      await runDispatcher(layout, layout.dispatcher, args);

      expect(await readRecord(layout, 'helper')).toBeNull();
      expect((await readRecord(layout, 'electron'))?.args).toEqual(args);
    });
  }
});

test('the flag in any other position is not dispatched', async () => {
  for (const args of [
    ['agent-harbor://open', '--background-process'],
    ['--no-sandbox', 'agent-harbor://open', '--background-process'],
    ['--disable-gpu', '--no-sandbox', '--background-process'],
  ]) {
    await withLayout(async layout => {
      await runDispatcher(layout, layout.dispatcher, args);

      expect(await readRecord(layout, 'helper')).toBeNull();
      expect((await readRecord(layout, 'electron'))?.args).toEqual(args);
    });
  }
});

test('no arguments start Electron with no arguments', async () => {
  await withLayout(async layout => {
    await runDispatcher(layout, layout.dispatcher, []);

    expect((await readRecord(layout, 'electron'))?.args).toEqual([]);
  });
});

test('a .deb or .rpm symlink in /usr/bin reaches the files beside the real script', async () => {
  await withLayout(async layout => {
    const bin = join(layout.records, '..', 'usr-bin');
    await mkdir(bin);
    const link = join(bin, 'agent-harbor-gui');
    await symlink(layout.dispatcher, link);

    await runDispatcher(layout, link, ['--no-sandbox']);
    expect((await readRecord(layout, 'electron'))?.args).toEqual(['--no-sandbox']);

    // Without an AppImage there is no image path to hand on.
    await runDispatcher(layout, link, ['--background-process']);
    const helper = await readRecord(layout, 'helper');
    expect(helper?.args).toEqual([]);
    expect(helper?.env).not.toHaveProperty('AH_BACKGROUND_APP_BIN');
    expect(helper?.env['AH_BACKGROUND_AH_BIN']).toBe(join(layout.root, 'resources', 'cli', 'ah'));
  });
});

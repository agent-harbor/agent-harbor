/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The version string every surface of the app reports, `<version> (<revision>)`
 * (specs/Packaging.md § "Version and revision stamp"; issue 2026-11-05, "macOS
 * and Windows releases report app version 0.0.0-dev").
 *
 * The version is `app.getVersion()`, passed in. The revision is
 * `agentHarbor.revision` in the packaged app's `package.json`, which
 * electron-builder's beforePack hook and nix/macos-app.nix write at packaging
 * time. No mocks: the reader runs against real `package.json` files in a
 * temporary directory laid out like the packaged app's root.
 */

import { test, expect } from '@playwright/test';
import { mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import { appVersionString, readSourceRevision } from '../app-version';

async function withAppDir(packageJson: string | null, body: (dir: string) => void): Promise<void> {
  const dir = await mkdtemp(join(tmpdir(), 'ah-app-version-'));
  try {
    if (packageJson !== null) await writeFile(join(dir, 'package.json'), packageJson);
    body(dir);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

test.describe('app version and revision', () => {
  test('a packaged app reports its version and the stamped revision', async () => {
    const pkg = JSON.stringify({
      name: 'agent-harbor-gui',
      version: '0.7.0',
      agentHarbor: { revision: '0123456789ab' },
    });
    await withAppDir(pkg, dir => {
      expect(readSourceRevision(dir)).toBe('0123456789ab');
      expect(appVersionString('0.7.0', dir)).toBe('0.7.0 (0123456789ab)');
    });
  });

  test('a development run without a stamp reports unknown', async () => {
    await withAppDir(JSON.stringify({ name: 'agent-harbor-gui', version: '0.6.17' }), dir => {
      expect(readSourceRevision(dir)).toBe('unknown');
      expect(appVersionString('0.6.17', dir)).toBe('0.6.17 (unknown)');
    });
  });

  test('a missing or unreadable package.json reports unknown', async () => {
    await withAppDir(null, dir => {
      expect(readSourceRevision(dir)).toBe('unknown');
    });
    await withAppDir('{ not json', dir => {
      expect(readSourceRevision(dir)).toBe('unknown');
    });
  });

  test('a stamp that is not a 12-character commit reports unknown', async () => {
    for (const revision of [
      123456789012,
      'unknown',
      '0123456',
      'zzzzzzzzzzzz',
      '0123456789abc',
      null,
    ]) {
      await withAppDir(JSON.stringify({ version: '0.7.0', agentHarbor: { revision } }), dir => {
        expect(readSourceRevision(dir), String(revision)).toBe('unknown');
      });
    }
  });
});

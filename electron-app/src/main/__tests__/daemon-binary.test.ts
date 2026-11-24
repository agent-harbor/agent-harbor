/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The app's daemon installer looks for the binary where the bundles ship it
 * (issue 2026-11-23-the-privileged-daemons-macos-installer-needs-an-arch-suffixed-binary-no-bundle-ships-and-rewrites-the-signed-bundle.org).
 *
 * No mocks: the tests read the real `electron-builder.yml` and
 * `nix/macos-app.nix` to learn where each bundle puts the daemon, and resolve
 * the installer's path against a real temporary `Resources/` laid out the
 * same way.
 */

import { test, expect } from '@playwright/test';
import { existsSync, readFileSync } from 'fs';
import { mkdir, mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import { DAEMON_BINARY_RELATIVE_PATH, daemonBinaryPath } from '../daemon-binary';

// The unit project runs from electron-app/ (as background-process.test.ts assumes).
const ELECTRON_APP = process.cwd();
const REPO_ROOT = join(ELECTRON_APP, '..');

/** The `to:` of every electron-builder extraResources entry built from the daemon. */
function electronBuilderDaemonDestinations(): string[] {
  const yml = readFileSync(join(ELECTRON_APP, 'electron-builder.yml'), 'utf8');
  const destinations: string[] = [];
  const lines = yml.split('\n');
  lines.forEach((line, i) => {
    if (/- from: .*apple-darwin\/release\/ah-fs-snapshots-daemon\s*$/.test(line)) {
      const to = /^\s*to:\s*(\S+)\s*$/.exec(lines[i + 1] ?? '');
      destinations.push(to ? to[1] : '<no to: line>');
    }
  });
  return destinations;
}

test('the installer resolves the path electron-builder ships the daemon at', () => {
  const destinations = electronBuilderDaemonDestinations();
  expect(destinations.length).toBeGreaterThan(0);
  for (const to of destinations) {
    expect(to).toBe(DAEMON_BINARY_RELATIVE_PATH);
  }
});

test('the Nix app ships the daemon at the same path', () => {
  const nix = readFileSync(join(REPO_ROOT, 'nix', 'macos-app.nix'), 'utf8');
  // cliPortable installs each listed binary as cli/$bin.
  expect(nix).toMatch(/for bin in [^;]*\bah-fs-snapshots-daemon\b[^;]*; do/);
  expect(nix).toContain('install -m 0755 "${cliBinaries}/bin/$bin" "cli/$bin"');
});

test('the installer finds the daemon in a bundle laid out as shipped, with no arch suffix', async () => {
  const resources = await mkdtemp(join(tmpdir(), 'daemon-binary-test-'));
  try {
    await mkdir(join(resources, 'cli'));
    await writeFile(join(resources, 'cli', 'ah-fs-snapshots-daemon'), 'daemon');
    const path = daemonBinaryPath(resources);
    expect(path).toBe(join(resources, 'cli', 'ah-fs-snapshots-daemon'));
    expect(existsSync(path)).toBe(true);
    expect(path).not.toMatch(/-(arm64|x64)$/);
  } finally {
    await rm(resources, { recursive: true, force: true });
  }
});

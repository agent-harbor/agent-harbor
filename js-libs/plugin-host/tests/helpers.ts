// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

/** Absolute path to the reference plugins directory (hello-panel, promotion-monitor). */
export function referencePluginsDir(): string {
  return fileURLToPath(new URL('../plugins', import.meta.url));
}

let helloPanelOnly: string | undefined;

/**
 * A plugins directory holding only the `hello-panel` reference plugin, for the
 * tests whose goldens describe a host that loads exactly that one plugin. The
 * reference directory also holds `promotion-monitor`, so it is linked into a
 * temporary directory (a junction on Windows, which needs no privilege).
 */
export function helloPanelPluginsDir(): string {
  if (!helloPanelOnly) {
    const dir = mkdtempSync(join(tmpdir(), 'ah-plugin-host-hello-only-'));
    symlinkSync(join(referencePluginsDir(), 'hello-panel'), join(dir, 'hello-panel'), 'junction');
    helloPanelOnly = dir;
    // Removes the link, not its target: rm does not follow symbolic links.
    process.once('exit', () => rmSync(dir, { recursive: true, force: true }));
  }
  return helloPanelOnly;
}

/** Absolute path to a test fixtures plugins directory. */
export function fixturePluginsDir(name: string): string {
  return fileURLToPath(new URL(`./fixtures/${name}`, import.meta.url));
}

/** Absolute path to the shared golden packets directory. */
export function goldensDir(): string {
  return fileURLToPath(
    new URL('../../../crates/ah-plugin-protocol/fixtures/goldens', import.meta.url),
  );
}

/** Load a shared golden packet by file stem. */
export function loadGolden(name: string): Record<string, unknown> {
  return JSON.parse(readFileSync(`${goldensDir()}/${name}.json`, 'utf8'));
}

/** Every shared golden packet file stem. */
export function allGoldenNames(): string[] {
  return readdirSync(goldensDir())
    .filter(f => f.endsWith('.json'))
    .map(f => f.replace(/\.json$/, ''))
    .sort();
}

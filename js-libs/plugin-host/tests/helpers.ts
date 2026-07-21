// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

/** Absolute path to the reference plugins directory (contains hello-panel). */
export function referencePluginsDir(): string {
  return fileURLToPath(new URL('../plugins', import.meta.url));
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

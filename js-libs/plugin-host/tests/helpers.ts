// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CORE_GITHUB_ID, type CoreServiceSource } from '../src/core-services.js';
import type { ProviderRef } from '../src/services.js';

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

/**
 * The broker half of a plugin context (`listProviders` / `invokeService`), as
 * the host offers it to a consumer of `forge.provider@1.1`, over a core
 * service source (e.g. the recorded `core:github`). A failed call rejects with
 * an `Error` carrying its `code`, as the worker API does. `calls` records each
 * call's method and arguments.
 */
export function brokeredForge(source: CoreServiceSource): {
  listProviders: (iface: string, repo?: unknown) => Promise<ProviderRef[]>;
  invokeService: (iface: string, provider: string, method: string, args: unknown) => Promise<any>;
  calls: { provider: string; method: string; args: unknown }[];
} {
  const calls: { provider: string; method: string; args: unknown }[] = [];
  return {
    calls,
    listProviders: async iface =>
      iface === 'forge.provider'
        ? [
            {
              plugin: CORE_GITHUB_ID,
              interface: { name: 'forge.provider', version: { major: 1, minor: 1 } },
              implName: CORE_GITHUB_ID,
            },
          ]
        : [],
    invokeService: async (iface, provider, method, args) => {
      calls.push({ provider, method, args });
      const answer = await source({
        pluginId: 'promotion-monitor',
        tenant: 't1',
        provider,
        interface: `${iface}@1.1`,
        method,
        args,
      });
      if (answer.ok) return answer.value;
      throw Object.assign(new Error(answer.error), { code: answer.code });
    },
  };
}

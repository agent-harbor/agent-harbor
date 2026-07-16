/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('Solid runtime bundling', () => {
  it('dedupes solid-js when shared WebUI source is aliased into the app', () => {
    const appConfigPath = resolve(process.cwd(), 'app.config.ts');
    const vitestConfigPath = resolve(process.cwd(), 'vitest.config.ts');
    const appConfig = readFileSync(appConfigPath, 'utf8');
    const vitestConfig = readFileSync(vitestConfigPath, 'utf8');

    const logPath = writeTestLog(
      'solid-runtime-dedupe',
      [
        `app_config=${appConfigPath}`,
        `vitest_config=${vitestConfigPath}`,
        `app_aliases_shared_source=${appConfig.includes('sharedSourceRoot')}`,
        `app_dedupes_solid=${appConfig.includes("dedupe: ['solid-js']")}`,
        `vitest_dedupes_solid=${vitestConfig.includes("dedupe: ['solid-js']")}`,
        'expected=shared-source components use the same Solid runtime as SolidStart routes',
      ].join('\n'),
    );

    expect(appConfig, `log: ${logPath}`).toContain('sharedSourceRoot');
    expect(appConfig, `log: ${logPath}`).toContain("dedupe: ['solid-js']");
    expect(vitestConfig, `log: ${logPath}`).toContain("dedupe: ['solid-js']");
  });

  it('keeps SSR hydration separate from the Electron CSR bootstrap', () => {
    const ssrEntryPath = resolve(process.cwd(), 'src/entry-client.tsx');
    const csrEntryPath = resolve(process.cwd(), 'src/entry-client-csr.tsx');
    const ssrEntry = readFileSync(ssrEntryPath, 'utf8');
    const csrEntry = readFileSync(csrEntryPath, 'utf8');

    const logPath = writeTestLog(
      'solid-client-entry-modes',
      [
        `ssr_entry=${ssrEntryPath}`,
        `csr_entry=${csrEntryPath}`,
        `ssr_uses_mount=${ssrEntry.includes('mount(() => <StartClient />')}`,
        `ssr_uses_render=${ssrEntry.includes('render(() => <StartClient />')}`,
        `csr_uses_render=${csrEntry.includes('render(() => <StartClient />')}`,
        `csr_initializes_hydration_state=${csrEntry.includes("typeof globalThis._$HY === 'undefined'")}`,
        'expected=SSR hydrates existing DOM while Electron renders into an empty static shell',
      ].join('\n'),
    );

    expect(ssrEntry, `log: ${logPath}`).toContain(
      "import { mount, StartClient } from '@solidjs/start/client'",
    );
    expect(ssrEntry, `log: ${logPath}`).toContain('mount(() => <StartClient />');
    expect(ssrEntry, `log: ${logPath}`).not.toContain('render(() => <StartClient />');
    expect(ssrEntry, `log: ${logPath}`).not.toContain('globalThis._$HY');

    expect(csrEntry, `log: ${logPath}`).toContain("import { render } from 'solid-js/web'");
    expect(csrEntry, `log: ${logPath}`).toContain('render(() => <StartClient />');
    expect(csrEntry, `log: ${logPath}`).toContain("typeof globalThis._$HY === 'undefined'");
  });

  it('keeps asynchronous file routes inside the router suspense boundary', () => {
    const appPath = resolve(process.cwd(), 'src/app.tsx');
    const app = readFileSync(appPath, 'utf8');

    const logPath = writeTestLog(
      'solid-router-suspense',
      [
        `app=${appPath}`,
        `imports_suspense=${app.includes('import { Suspense, onMount }')}`,
        `router_root_suspends=${app.includes('root={props => <Suspense>{props.children}</Suspense>')}`,
        'expected=the server emits the same async route tree that the client hydrates',
      ].join('\n'),
    );

    expect(app, `log: ${logPath}`).toContain('import { Suspense, onMount }');
    expect(app, `log: ${logPath}`).toContain(
      'root={props => <Suspense>{props.children}</Suspense>}',
    );
  });
});

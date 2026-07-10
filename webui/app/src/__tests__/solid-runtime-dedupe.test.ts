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
});

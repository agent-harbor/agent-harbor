/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 * Runs the real Playwright CLI and repository reporter; no browser or mock is
 * needed because the fixture intentionally skips every selected test.
 */
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs';
import { resolve, join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { expect, it } from 'vitest';

it('fails a Playwright run in which every selected test skipped', () => {
  const root = resolve(process.cwd(), '../..');
  const parent = join(root, 'webui/e2e-tests/.tmp');
  mkdirSync(parent, { recursive: true });
  const directory = mkdtempSync(join(parent, 'all-skipped-'));
  try {
    writeFileSync(
      join(directory, 'empty.spec.ts'),
      "import { test } from '@playwright/test'; test.skip('disabled live test', () => {});\n",
    );
    writeFileSync(
      join(directory, 'playwright.config.ts'),
      `export default { testDir: '.', reporter: [[${JSON.stringify(join(root, 'webui/e2e-tests/reporters/minimal-reporter.ts'))}]] };\n`,
    );
    const result = spawnSync(
      process.execPath,
      [
        join(root, 'node_modules/playwright/cli.js'),
        'test',
        '--config',
        join(directory, 'playwright.config.ts'),
      ],
      { cwd: directory, encoding: 'utf8', timeout: 30000 },
    );
    const log = join(parent, `all-skipped-${Date.now()}.log`);
    writeFileSync(log, result.stdout + result.stderr);
    expect(result.status, `Playwright output: ${log}`).toBe(1);
    expect(result.stdout + result.stderr).toContain('No tests ran');
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 35000);

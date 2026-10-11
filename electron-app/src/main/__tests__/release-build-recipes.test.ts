/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The release recipes that bundle the main process build the workspace
 * libraries it bundles first.
 *
 * The main process imports `@agent-harbor/webui-shared` (the tray's
 * derived-mockup disclaimer view-model) and `@agent-harbor/rest-client`, and
 * both resolve through their package `exports` to a `dist/` directory that a
 * fresh checkout does not have. `yarn build:libs` produces it; the package
 * scripts (`build`, `build:dev`, `type-check`) run it, but a root `Justfile`
 * recipe that calls `yarn vite build` directly skips it, and on a fresh
 * checkout Vite then fails with
 *
 *   Rollup failed to resolve import
 *   "@agent-harbor/webui-shared/viewmodel/mockup-disclaimer-vm"
 *
 * which is what `build-electron-linux-x64` / `-arm64` (the Linux release and
 * CI packaging recipes) did. Building the app for real to prove this costs
 * minutes and a clean tree, so the recipe text is checked instead: every
 * recipe line that runs Vite in `electron-app` must run `build:libs` before it
 * in the same command. No mocks.
 */

import { test, expect } from '@playwright/test';
import { mkdirSync, readFileSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import { fileURLToPath } from 'url';

const JUSTFILE = fileURLToPath(new URL('../../../../Justfile', import.meta.url));

/** Recipe name → its body lines, for every recipe in the Justfile. */
function recipes(justfile: string): Map<string, string[]> {
  const result = new Map<string, string[]>();
  let current: string | undefined;
  for (const line of justfile.split('\n')) {
    const header = /^([A-Za-z0-9_-]+)(?:\s[^:=]*)?:(?!=)/.exec(line);
    if (header && !line.startsWith(' ') && !line.startsWith('\t')) {
      current = header[1];
      result.set(current, []);
      continue;
    }
    if (current && /^\s+\S/.test(line)) {
      result.get(current)!.push(line.trim());
    } else if (line.trim() !== '' && !line.startsWith('#')) {
      current = undefined;
    }
  }
  return result;
}

test.describe('Electron release recipes', () => {
  test('every recipe that bundles the main process builds the bundled libraries first', () => {
    const all = recipes(readFileSync(JUSTFILE, 'utf8'));
    const offenders: string[] = [];
    let checked = 0;
    for (const [name, lines] of all) {
      for (const line of lines) {
        if (!/cd electron-app\b/.test(line) || !/\byarn vite build\b/.test(line)) continue;
        checked += 1;
        const libs = line.indexOf('yarn build:libs');
        if (libs === -1 || libs > line.indexOf('yarn vite build')) {
          offenders.push(`${name}: ${line}`);
        }
      }
    }
    // The Linux release recipes are what this guards; if they stop matching,
    // the check has silently lost its subject.
    expect(all.has('build-electron-linux-x64')).toBe(true);
    expect(all.has('build-electron-linux-arm64')).toBe(true);
    const logDir = join(tmpdir(), 'ah-electron-unit-logs');
    mkdirSync(logDir, { recursive: true });
    const log = join(logDir, `release-build-recipes-${process.pid}-${Date.now()}.log`);
    writeFileSync(log, `checked ${checked} recipe line(s)\n${offenders.join('\n')}\n`);
    expect(checked, `log: ${log}`).toBeGreaterThanOrEqual(2);
    expect(offenders, `log: ${log}`).toEqual([]);
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Health window, end to end (M9, HLTH-AREQ3; `specs/Agent-Harbor-GUI.md` § "Health
 * Page"): opened from the application menu, it lists the issues of `ah health --checks
 * all --json` with the daemon stopped or of another build, runs a fix by keyboard, and
 * passes an axe scan.
 *
 * Mock justification: the `ah` binary is a stand-in shell script that prints invented
 * fixtures, because a real `ah health` would read this host's daemon and grants, and a
 * fix would raise a real macOS prompt. The page, its preload, the IPC and the main
 * process's contract are the real ones. No daemon, no network and no secret is involved.
 *
 * Status: written, not yet run. It needs an Electron window (a display) and a built
 * `dist-electron`; see the M9 NEEDS-LIVE line in the milestone.
 */

import { test, expect, _electron as electron } from '@playwright/test';
import type { ElectronApplication, Page } from 'playwright';
import { chmod, mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

import { resolveElectronExecutable } from './helpers/electron-path';
import {
  closeElectronApp,
  ELECTRON_LAUNCH_TIMEOUT_MS,
  ELECTRON_TEST_TIMEOUT_MS,
} from './helpers/electron-lifecycle';

const __dirname = dirname(fileURLToPath(import.meta.url));

test.setTimeout(ELECTRON_TEST_TIMEOUT_MS);

const DAEMON_MISMATCH = {
  id: 'daemon.build-mismatch',
  severity: 'error',
  summary: 'The Agent Harbor daemon is running another build.',
  fix: {
    action: 'fix-daemon',
    argv: ['ah', 'health', 'fix-daemon'],
    interactive: true,
    privileged: false,
  },
};

const DAEMON_UNREACHABLE = {
  id: 'daemon.unreachable',
  severity: 'warning',
  summary: 'The Agent Harbor daemon does not answer on its control socket.',
  detail: 'Start it with `ah daemon start`.',
};

const ACCESSIBILITY = {
  id: 'desktop.accessibility-grant-missing',
  severity: 'error',
  summary: 'Agent Harbor does not have the Accessibility permission.',
  fix: {
    action: 'fix-accessibility',
    argv: ['ah', 'health', 'fix-accessibility'],
    interactive: true,
    privileged: false,
  },
};

/** The reply of `ah health --checks all --json` for a given issue list (invented). */
function reply(issues: unknown[]): string {
  return JSON.stringify({ schemaVersion: 1, checks: [], issues });
}

/** Write the stand-in `ah`: each argv answers from a fixture file in `dir`. */
async function writeFakeAh(
  dir: string,
  snapshot: string,
  fixAccessibility: string,
): Promise<string> {
  const snapshotPath = join(dir, 'snapshot.json');
  const fixPath = join(dir, 'fix-accessibility.json');
  await writeFile(snapshotPath, snapshot);
  await writeFile(fixPath, fixAccessibility);
  const path = join(dir, 'ah');
  await writeFile(
    path,
    [
      '#!/bin/sh',
      '# M9 Health-page fixture: invented `ah health` output, no daemon, no grant.',
      'case "$*" in',
      `  "health --checks all --json") cat '${snapshotPath}' ;;`,
      `  "health fix-accessibility --json --yes") cat '${fixPath}'; exit 1 ;;`,
      '  *) exit 2 ;;',
      'esac',
      '',
    ].join('\n'),
  );
  await chmod(path, 0o755);
  return path;
}

async function launchWithFakeAh(scratch: string, fakeAh: string): Promise<ElectronApplication> {
  return electron.launch({
    executablePath: resolveElectronExecutable(),
    args: [
      join(__dirname, '../dist-electron/index.js'),
      `--user-data-dir=${join(scratch, 'user-data')}`,
    ],
    timeout: ELECTRON_LAUNCH_TIMEOUT_MS,
    env: { ...process.env, NODE_ENV: 'test', AH_BINARY: fakeAh },
  });
}

/** Open the Health window from the application menu and return its page. */
async function openHealth(app: ElectronApplication): Promise<Page> {
  await app.firstWindow();
  await app.evaluate(({ Menu }) => {
    const item = Menu.getApplicationMenu()?.getMenuItemById('health');
    if (!item) throw new Error('no "Health…" item in the application menu');
    if (item.label !== 'Health…') throw new Error(`menu item reads ${item.label}`);
    item.click();
  });
  let page: Page | undefined;
  await expect
    .poll(
      () => {
        page = app.windows().find(window => window.url().includes('renderer/health/index.html'));
        return page !== undefined;
      },
      { timeout: 30_000 },
    )
    .toBe(true);
  await page!.waitForSelector('[data-testid="health-page"]', { timeout: 30_000 });
  return page!;
}

test.describe('Health window', () => {
  // The stand-in `ah` is a POSIX shell script.
  test.skip(process.platform === 'win32', 'the fixture `ah` is a shell script');

  let app: ElectronApplication | undefined;
  let scratch: string | null = null;

  test.afterEach(async () => {
    await closeElectronApp(app);
    app = undefined;
    if (scratch) await rm(scratch, { recursive: true, force: true });
    scratch = null;
  });

  test('lists a daemon of another build and an unreachable daemon, with a fix button', async () => {
    scratch = await mkdtemp(join(tmpdir(), 'ah-m9-health-'));
    const fakeAh = await writeFakeAh(
      scratch,
      reply([DAEMON_MISMATCH, DAEMON_UNREACHABLE]),
      reply([]),
    );
    app = await launchWithFakeAh(scratch, fakeAh);
    const page = await openHealth(app);

    await expect(page.getByTestId(`health-issue-${DAEMON_MISMATCH.id}`)).toBeVisible();
    await expect(page.getByTestId(`health-issue-${DAEMON_UNREACHABLE.id}`)).toBeVisible();
    await expect(page.getByTestId(`health-fix-${DAEMON_MISMATCH.id}`)).toHaveText(
      'Restart the Agent Harbor daemon',
    );
    await expect(page.getByTestId(`health-fix-${DAEMON_UNREACHABLE.id}`)).toHaveCount(0);
  });

  test('a missing grant is fixed by keyboard, and the outcome is announced politely', async () => {
    scratch = await mkdtemp(join(tmpdir(), 'ah-m9-health-'));
    const granted = JSON.stringify({
      grant: 'accessibility',
      applicable: true,
      before: 'denied',
      after: 'denied',
      outcome: 'needs-user-action',
      holder: 'Agent Harbor',
      restart_required: false,
      changes: [{ action: 'raise-accessibility-prompt', outcome: 'done' }],
      next_steps: ['Switch on Agent Harbor in System Settings.'],
    });
    const fakeAh = await writeFakeAh(scratch, reply([ACCESSIBILITY]), granted);
    app = await launchWithFakeAh(scratch, fakeAh);
    const page = await openHealth(app);

    const fix = page.getByTestId(`health-fix-${ACCESSIBILITY.id}`);
    await fix.focus();
    await page.keyboard.press('Enter');

    await expect(page.getByTestId('health-status').first()).toContainText(
      'Switch on Agent Harbor in System Settings.',
    );
    await expect(page.getByTestId('health-live')).toContainText('Finish the step below');
    await expect(page.getByRole('button', { name: /Open System Settings/ })).toBeVisible();
  });

  test('the page has no axe violations', async () => {
    scratch = await mkdtemp(join(tmpdir(), 'ah-m9-health-'));
    const fakeAh = await writeFakeAh(scratch, reply([DAEMON_MISMATCH, ACCESSIBILITY]), reply([]));
    app = await launchWithFakeAh(scratch, fakeAh);
    const page = await openHealth(app);

    await page.addScriptTag({
      path: join(__dirname, '../../node_modules/axe-core/axe.min.js'),
    });
    const violations = await page.evaluate(async () => {
      const axe = (
        window as unknown as {
          axe: {
            run: (context: Document, options: object) => Promise<{ violations: { id: string }[] }>;
          };
        }
      ).axe;
      const result = await axe.run(document, { runOnly: ['wcag2a', 'wcag2aa', 'wcag22aa'] });
      return result.violations.map(violation => violation.id);
    });
    expect(violations).toEqual([]);
  });
});

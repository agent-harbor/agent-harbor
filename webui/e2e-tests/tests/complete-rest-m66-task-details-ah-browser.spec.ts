/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { randomUUID } from 'node:crypto';
import { accessSync, constants, mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { spawn } from 'node:child_process';

import { expect, test } from '@playwright/test';
import { TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';
import {
  seedM66StartingPointMockResponses,
  startingPointId,
  taskId,
} from '../test-helpers/m66-task-details-starting-points';

interface CommandResult {
  status: number | null;
  signal: NodeJS.Signals | null;
  stdout: string;
  stderr: string;
  timedOut: boolean;
}

interface AhBrowserEnvelope {
  status: string;
  result?: {
    payload?: Record<string, unknown>;
  };
  error?: {
    code?: string;
    message?: string;
  } | null;
}

function repoRoot(): string {
  return resolve(process.cwd(), '../..');
}

function isExecutable(path: string): boolean {
  try {
    accessSync(path, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function ahCommand(args: string[]): { command: string; args: string[] } {
  if (process.env.AH_BIN) {
    return { command: process.env.AH_BIN, args };
  }
  // Look for a pre-built `ah` binary. On Windows the binary is `ah.exe`;
  // on Unix it has no extension. Falling through to `cargo run` on
  // Windows is a trap: cargo doesn't propagate the SIGTERM `runAhCommand`
  // sends on its 300s timeout, so `ah browser run-script` runs to
  // completion (or hangs indefinitely) instead of being killed. That
  // reliably drives the outer Playwright 420s test-timeout, which is
  // how M66 was silently timing out on Windows.
  const suffix = process.platform === 'win32' ? '.exe' : '';
  const builtAh = resolve(repoRoot(), `target/debug/ah${suffix}`);
  if (isExecutable(builtAh)) {
    return { command: builtAh, args };
  }
  return { command: 'cargo', args: ['run', '--quiet', '--bin', 'ah', '--', ...args] };
}

function runAhCommand(
  args: string[],
  input: string,
  env: NodeJS.ProcessEnv,
  timeoutMs = 120_000,
): Promise<CommandResult> {
  return new Promise((resolveCommand, reject) => {
    const invocation = ahCommand(args);
    const child = spawn(invocation.command, invocation.args, {
      cwd: repoRoot(),
      env,
      stdio: ['pipe', 'pipe', 'pipe'],
    });

    let stdout = '';
    let stderr = '';
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill('SIGTERM');
    }, timeoutMs);

    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', chunk => {
      stdout += chunk;
    });
    child.stderr.on('data', chunk => {
      stderr += chunk;
    });
    child.on('error', reject);
    child.on('close', (status, signal) => {
      clearTimeout(timer);
      resolveCommand({ status, signal, stdout, stderr, timedOut });
    });

    child.stdin.end(input);
  });
}

function writeCommandLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui-e2e');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function buildBrowserScript(baseUrl: string): string {
  const pageUrl = new URL(`/tasks/${taskId}`, baseUrl).toString();
  return `
const pageUrl = ${JSON.stringify(pageUrl)};
const waitForHydration = async () => {
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const hydrated = await browser.evaluate(() => document.body.dataset.hydrated === 'true');
    if (hydrated) return;
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  throw new Error('Solid hydration did not complete');
};

browser.clearNetwork();
await browser.goto(pageUrl, { waitUntil: 'domcontentloaded', timeout: 60000 });
await browser.waitFor('[data-testid="task-details"]', { timeout: 60000 });
await waitForHydration();
await browser.waitFor('[data-testid="task-details-status-bar"]', { timeout: 60000 });
await browser.waitFor('[data-testid="starting-point-event"]', { timeout: 60000 });
// Let the page's first requests settle before reading what it asked for.
await new Promise(resolve => setTimeout(resolve, 2000));

const networkEntries = await browser.network();
return {
  hydrated: await browser.evaluate(() => document.body.dataset.hydrated ?? null),
  // The starting point is the activity timeline's first event (operator,
  // 2026-11-18); the status-bar chips are gone.
  startingPointEvent: await browser.evaluate(() => {
    const event = document.querySelector('[data-testid="starting-point-event"]');
    const first = document.querySelector(
      '[data-testid="activity-timeline-scroll-container"] [data-testid="activity-card"]',
    );
    return {
      count: document.querySelectorAll('[data-testid="starting-point-event"]').length,
      firstCardType: first?.getAttribute('data-card-type') ?? null,
      name: event?.querySelector('[data-testid="starting-point-name"]')?.textContent ?? null,
      headline:
        event?.querySelector('[data-testid="starting-point-headline"]')?.textContent ?? null,
    };
  }),
  startingPointChips: await browser.evaluate(
    () =>
      document.querySelectorAll(
        '[data-testid="task-details-starting-point-summary"], [data-testid="task-details-starting-point-maintenance-status"], [data-testid="task-details-starting-point-image-gc-status"]',
      ).length,
  ),
  statusBar: await browser.evaluate(
    () => document.querySelector('[data-testid="task-details-status-bar"]') !== null,
  ),
  startingPointApiRequests: networkEntries
    .filter(entry => entry.url.includes('/api/v1/starting-points/'))
    .map(entry => ({ url: entry.url, method: entry.method, status: entry.status })),
};
`;
}

// Give this test a load-tolerant budget. In practice the underlying
// `ah browser run-script` completes in well under a minute even cold
// (once the Windows lifecycle-host inheritance hang was fixed in
// `spawn_lifecycle_host`), but the SSR pre-warm + a slow Windows CI host
// can still stack ~2 minutes onto the wall clock. Budget accordingly:
// give `runAhCommand` 720s and Playwright's outer timeout 900s.
// Linux/macOS launches are much faster (~10s) so the loose budget
// doesn't slow CI on those hosts. See
// `project_webui_e2e_m66_windows_gap` in the auto-memory index.
const M66_TEST_TIMEOUT_MS = 900_000;
const M66_RUN_AH_COMMAND_TIMEOUT_MS = 720_000;

test.describe('Complete REST M66 Task Details via ah browser', () => {
  test('e2e_complete_rest_m66_task_details_ah_browser_shows_the_starting_point_as_the_first_timeline_event', async ({
    browserName,
  }, testInfo) => {
    testInfo.setTimeout(M66_TEST_TIMEOUT_MS);

    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
    const profileRoot = testInfo.outputPath('browser-profiles');
    const automationRoot = testInfo.outputPath('browser-sessions');
    const env: NodeJS.ProcessEnv = {
      ...process.env,
      AGENT_BROWSER_PROFILES_DIR: profileRoot,
      AH_AUTOMATION_SESSIONS_DIR: automationRoot,
      AH_BROWSER_SCRIPT_BACKEND: 'playwright',
      AH_BROWSER_DOCTOR_CANARY_MODE: 'local',
    };
    let testFailure: unknown;
    let cleanupFailure: Error | undefined;

    try {
      await seedM66StartingPointMockResponses(defaultContext);

      const result = await runAhCommand(
        ['browser', 'run-script', '--profile', 'm66-webui', '--timeout', '90', '--json'],
        buildBrowserScript(process.env.BASE_URL || 'http://localhost:3002'),
        env,
        M66_RUN_AH_COMMAND_TIMEOUT_MS,
      );
      const logPath = writeCommandLog(
        'm66-ah-browser-run-script',
        [
          `status=${result.status}`,
          `signal=${result.signal ?? ''}`,
          `timedOut=${result.timedOut}`,
          `browserName=${browserName}`,
          '--- stdout ---',
          result.stdout,
          '--- stderr ---',
          result.stderr,
        ].join('\n'),
      );

      expect(result.timedOut, `log: ${logPath}`).toBe(false);
      expect(result.status, `log: ${logPath}`).toBe(0);

      const envelope = JSON.parse(result.stdout) as AhBrowserEnvelope;
      expect(envelope.status, `log: ${logPath}`).toBe('ok');
      expect(envelope.error, `log: ${logPath}`).toBeNull();
      const payload = envelope.result?.payload;
      expect(payload, `log: ${logPath}`).toBeTruthy();

      expect(payload?.hydrated, `log: ${logPath}`).toBe('true');
      // The page loads the session launched from a starting-point image and
      // opens its timeline with the STARTED event; the status-bar chips are
      // gone, and the build and image-cleanup statuses are read once each
      // (operator, 2026-11-18: "The starting point is a timeline event").
      expect(payload?.statusBar, `log: ${logPath}`).toBe(true);
      expect(payload?.startingPointChips, `log: ${logPath}`).toBe(0);
      const startingPointEvent = payload?.startingPointEvent as
        | {
            count: number;
            firstCardType: string | null;
            name: string | null;
            headline: string | null;
          }
        | undefined;
      expect(startingPointEvent?.count, `log: ${logPath}`).toBe(1);
      expect(startingPointEvent?.firstCardType, `log: ${logPath}`).toBe('started');
      expect(startingPointEvent?.name, `log: ${logPath}`).toBe(startingPointId);
      expect(startingPointEvent?.headline, `log: ${logPath}`).toContain(
        `Started from ${startingPointId}`,
      );
      const startingPointApiRequests = payload?.startingPointApiRequests as
        | Array<{ url: string; method: string; status: number }>
        | undefined;
      const paths = (startingPointApiRequests ?? []).map(entry => new URL(entry.url).pathname);
      expect(paths.sort(), `log: ${logPath}`).toEqual([
        '/api/v1/starting-points/branch-maintenance/status',
        '/api/v1/starting-points/gc/status',
      ]);
    } catch (error) {
      testFailure = error;
    } finally {
      const kill = await runAhCommand(
        ['browser', 'instance', 'kill', '--all', '--json'],
        '',
        env,
        60_000,
      );
      if (kill.status !== 0) {
        const logPath = writeCommandLog(
          'm66-ah-browser-kill',
          [
            `status=${kill.status}`,
            `signal=${kill.signal ?? ''}`,
            `timedOut=${kill.timedOut}`,
            '--- stdout ---',
            kill.stdout,
            '--- stderr ---',
            kill.stderr,
          ].join('\n'),
        );
        cleanupFailure = new Error(`failed to clean up ah browser instance; log: ${logPath}`);
      }
      try {
        await defaultContext.cleanup();
      } catch (error) {
        cleanupFailure ??= error instanceof Error ? error : new Error(String(error));
      }
    }

    if (testFailure !== undefined) {
      throw testFailure;
    }
    if (cleanupFailure !== undefined) {
      throw cleanupFailure;
    }
  });
});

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
  expectedStartingPointObservability,
  seedM66StartingPointMockResponses,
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
const readByTestId = async testId =>
  browser.evaluate(
    id => document.querySelector(\`[data-testid="\${id}"]\`)?.textContent?.trim() ?? null,
    testId,
  );
const attrByTestId = async (testId, name) =>
  browser.evaluate(
    (id, attrName) => document.querySelector(\`[data-testid="\${id}"]\`)?.getAttribute(attrName) ?? null,
    testId,
    name,
  );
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
await browser.waitFor('[data-testid="task-details-starting-point-summary"]', { timeout: 60000 });
await browser.waitFor('[data-testid="task-details-starting-point-maintenance-status"]', { timeout: 60000 });
await browser.waitFor('[data-testid="task-details-starting-point-image-gc-status"]', { timeout: 60000 });
await browser.waitForText(${JSON.stringify(expectedStartingPointObservability.imageGcState)}, {
  timeout: 60000,
});

const networkEntries = await browser.network();
return {
  hydrated: await browser.evaluate(() => document.body.dataset.hydrated ?? null),
  selectedStartingPointId: await readByTestId('task-details-selected-starting-point-id'),
  selectedArtifactIdentity: await readByTestId('task-details-selected-artifact-identity'),
  fallbackReason: await readByTestId('task-details-starting-point-fallback-reason'),
  branchMaintenanceState: await readByTestId('task-details-starting-point-maintenance-state'),
  branchMaintenanceCommit: await readByTestId('task-details-starting-point-maintenance-commit'),
  branchMaintenanceSelectedArtifact: await readByTestId('task-details-starting-point-maintenance-selected-artifact'),
  branchMaintenanceMessage: await readByTestId('task-details-starting-point-maintenance-message'),
  imageGcState: await readByTestId('task-details-starting-point-image-gc-state'),
  imageGcCount: await readByTestId('task-details-starting-point-image-gc-count'),
  imageGcIntents: await readByTestId('task-details-starting-point-image-gc-intents'),
  imageGcGroup: await readByTestId('task-details-starting-point-image-gc-group'),
  imageGcMessage: await readByTestId('task-details-starting-point-image-gc-message'),
  imageGcTitle: await attrByTestId('task-details-starting-point-image-gc-status', 'title'),
  startingPointApiUrls: networkEntries
    .map(entry => entry.url)
    .filter(url => url.includes('/api/v1/starting-points/')),
};
`;
}

// On Windows a fresh Playwright chromium launch — even for a trivial
// `return { ok: 1 };` script — takes ~3.5 minutes on this developer host,
// dominated by chromium startup + first-request navigation. The bare
// runtime cost is not a `read_process_info` bug (`28414e137` fixed the
// earlier `unsupported platform` failure and 4/4 sampled crate tests
// pass), it's just how long a Windows Playwright cold-start takes.
// Budget accordingly: give `runAhCommand` 720s and Playwright's outer
// timeout 900s so the ordinary Windows cold-launch case doesn't
// silently drive the 420s test timeout. Linux/macOS launches are much
// faster (~10s) so the loose budget doesn't slow CI on those hosts.
// See `project_webui_e2e_m66_windows_gap` in the auto-memory index.
const M66_TEST_TIMEOUT_MS = 900_000;
const M66_RUN_AH_COMMAND_TIMEOUT_MS = 720_000;

test.describe('Complete REST M66 Task Details via ah browser', () => {
  test('e2e_complete_rest_m66_task_details_ah_browser_renders_starting_point_observability', async ({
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
      expect(payload?.selectedStartingPointId, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.selectedStartingPointId,
      );
      expect(payload?.selectedArtifactIdentity, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.selectedArtifactIdentity,
      );
      expect(payload?.fallbackReason, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.fallbackReason,
      );
      expect(payload?.branchMaintenanceState, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.branchMaintenanceState,
      );
      expect(payload?.branchMaintenanceCommit, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.branchMaintenanceCommit,
      );
      expect(payload?.branchMaintenanceSelectedArtifact, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.branchMaintenanceSelectedArtifact,
      );
      expect(payload?.branchMaintenanceMessage, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.branchMaintenanceMessage,
      );
      expect(payload?.imageGcState, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.imageGcState,
      );
      expect(payload?.imageGcCount, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.imageGcCount,
      );
      expect(payload?.imageGcIntents, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.imageGcIntents,
      );
      expect(payload?.imageGcGroup, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.imageGcGroup,
      );
      expect(payload?.imageGcMessage, `log: ${logPath}`).toBe(
        expectedStartingPointObservability.imageGcMessage,
      );
      expect(String(payload?.imageGcTitle), `log: ${logPath}`).toMatch(
        expectedStartingPointObservability.reconciliationTitle,
      );

      const startingPointApiUrls = payload?.startingPointApiUrls as string[] | undefined;
      expect(
        startingPointApiUrls?.some(url =>
          url.includes('/api/v1/starting-points/branch-maintenance/status'),
        ),
        `log: ${logPath}`,
      ).toBe(true);
      expect(
        startingPointApiUrls?.some(url => url.includes('/api/v1/starting-points/gc/status')),
        `log: ${logPath}`,
      ).toBe(true);

      const branchRequests = await defaultContext.verifyRequest({
        method: 'GET',
        urlPattern: '/api/v1/starting-points/branch-maintenance/status',
      });
      const gcRequests = await defaultContext.verifyRequest({
        method: 'GET',
        urlPattern: '/api/v1/starting-points/gc/status',
      });
      expect(branchRequests.length, `log: ${logPath}`).toBeGreaterThan(0);
      expect(gcRequests.length, `log: ${logPath}`).toBeGreaterThan(0);
      expect(
        branchRequests.some(request => request.url.includes('branch-maintenance/status')),
        `log: ${logPath}`,
      ).toBe(true);
      expect(
        gcRequests.some(request => request.url.includes('gc/status')),
        `log: ${logPath}`,
      ).toBe(true);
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

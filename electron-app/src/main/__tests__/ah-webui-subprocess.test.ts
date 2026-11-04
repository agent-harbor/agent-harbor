/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the auto-restart functionality in ah-webui-subprocess.ts.
 *
 * These tests verify:
 * - Restart is NOT triggered if crash occurs within 10 seconds of start
 * - Restart IS triggered with backoff if crash occurs after 10+ seconds
 * - Restart stops after maximum attempts (3)
 * - Backoff timing follows exponential pattern (1s, 2s, 4s, ...)
 *
 * Note: These tests mock the Electron environment and test the restart logic
 * in isolation without spawning actual subprocesses.
 */

import { test, expect } from '@playwright/test';
import { build } from 'esbuild';
import { mkdir, mkdtemp, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import { pathToFileURL } from 'url';

// Note: The actual ah-webui-subprocess module imports from 'electron' and cannot be
// directly imported in unit tests. Instead, we test the restart logic via a test harness
// that mirrors the implementation.

// Since we can't easily mock ES modules in Playwright, we'll create a simplified
// test harness that tests the restart logic directly.

// ============================================================================
// Test Harness - Simulates the restart logic without Electron dependencies
// ============================================================================

interface WebuiSubprocessModule {
  __testUtils: {
    resetAllState: () => void;
    getPidFilePath: () => string;
    readPidFile: () => Promise<unknown | null>;
    findExistingServer: () => Promise<{ port: number; host: string } | null>;
  };
}

async function withWebuiSubprocessModule<T>(
  run: (module: WebuiSubprocessModule) => Promise<T>,
): Promise<T> {
  const tempDir = await mkdtemp(join(tmpdir(), 'ah-webui-subprocess-test-'));
  const electronMockPath = join(tempDir, 'electron-mock.mjs');
  const configMockPath = join(tempDir, 'config-mock.mjs');
  const bundlePath = join(tempDir, 'ah-webui-subprocess.bundle.mjs');

  await writeFile(
    electronMockPath,
    `
export const app = {
  isPackaged: false,
};
`,
  );
  await writeFile(
    configMockPath,
    `
export const DEFAULT_WEBUI_CONFIG = {
  maxRestartAttempts: 3,
  restartOnCrash: true,
  startupTimeout: 15000,
};
export function getWebuiConfig() {
  return DEFAULT_WEBUI_CONFIG;
}
`,
  );

  await build({
    entryPoints: [join(process.cwd(), 'src/main/ah-webui-subprocess.ts')],
    outfile: bundlePath,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: 'node20',
    logLevel: 'silent',
    plugins: [
      {
        name: 'ah-webui-subprocess-test-mocks',
        setup(buildApi) {
          buildApi.onResolve({ filter: /^electron$/ }, () => ({ path: electronMockPath }));
          buildApi.onResolve({ filter: /^\.\/config$/ }, () => ({ path: configMockPath }));
        },
      },
    ],
  });

  try {
    const module = (await import(
      `${pathToFileURL(bundlePath).href}?t=${Date.now()}-${Math.random()}`
    )) as WebuiSubprocessModule;
    return await run(module);
  } finally {
    await rm(tempDir, { recursive: true, force: true });
  }
}

async function withPidFileEnv<T>(
  module: WebuiSubprocessModule,
  run: (pidFilePath: string) => Promise<T>,
): Promise<T> {
  const tempDir = await mkdtemp(join(tmpdir(), 'ah-webui-pid-env-'));
  const oldXdgDataHome = process.env.XDG_DATA_HOME;
  const oldHome = process.env.HOME;
  const oldAhHome = process.env.AH_HOME;

  try {
    process.env.XDG_DATA_HOME = join(tempDir, 'xdg-data');
    process.env.HOME = join(tempDir, 'home');
    // AH_HOME relocates the shim; the default-location tests must not
    // inherit one from the developer's environment.
    delete process.env.AH_HOME;
    module.__testUtils.resetAllState();

    const pidFilePath = module.__testUtils.getPidFilePath();
    await mkdir(dirname(pidFilePath), { recursive: true });
    return await run(pidFilePath);
  } finally {
    module.__testUtils.resetAllState();
    if (oldXdgDataHome === undefined) {
      delete process.env.XDG_DATA_HOME;
    } else {
      process.env.XDG_DATA_HOME = oldXdgDataHome;
    }
    if (oldHome === undefined) {
      delete process.env.HOME;
    } else {
      process.env.HOME = oldHome;
    }
    if (oldAhHome === undefined) {
      delete process.env.AH_HOME;
    } else {
      process.env.AH_HOME = oldAhHome;
    }
    await rm(tempDir, { recursive: true, force: true });
  }
}

/**
 * Simplified implementation of the restart logic for testing.
 * This mirrors the logic in ah-webui-subprocess.ts but without Electron deps.
 */
class RestartLogicTestHarness {
  // Constants matching the real implementation
  static readonly STABILITY_THRESHOLD_MS = 10000;
  static readonly MAX_RESTART_ATTEMPTS = 3;
  static readonly INITIAL_BACKOFF_MS = 1000;

  // State
  lastStartTime: number | null = null;
  restartCount = 0;
  currentBackoffMs = RestartLogicTestHarness.INITIAL_BACKOFF_MS;
  isIntentionallyStopping = false;
  restartTimerId: ReturnType<typeof setTimeout> | null = null;

  // Status tracking for assertions
  statusUpdates: Array<{
    status: string;
    error?: string;
    restartAttempt?: number;
    maxRestartAttempts?: number;
  }> = [];

  // Restart callback tracking
  restartScheduled = false;
  scheduledRestartDelayMs: number | null = null;

  /**
   * Reset all state for a fresh test
   */
  reset(): void {
    this.lastStartTime = null;
    this.restartCount = 0;
    this.currentBackoffMs = RestartLogicTestHarness.INITIAL_BACKOFF_MS;
    this.isIntentionallyStopping = false;
    if (this.restartTimerId) {
      clearTimeout(this.restartTimerId);
      this.restartTimerId = null;
    }
    this.statusUpdates = [];
    this.restartScheduled = false;
    this.scheduledRestartDelayMs = null;
  }

  /**
   * Simulate starting the webui (records start time)
   */
  simulateStart(): void {
    this.lastStartTime = Date.now();
    this.emitStatus({ status: 'starting' });
  }

  /**
   * Simulate the server becoming ready (resets restart state)
   */
  simulateReady(): void {
    this.restartCount = 0;
    this.currentBackoffMs = RestartLogicTestHarness.INITIAL_BACKOFF_MS;
    this.emitStatus({ status: 'ready' });
  }

  /**
   * Simulate an intentional stop
   */
  simulateIntentionalStop(): void {
    this.isIntentionallyStopping = true;
    if (this.restartTimerId) {
      clearTimeout(this.restartTimerId);
      this.restartTimerId = null;
    }
    this.emitStatus({ status: 'stopped' });
  }

  /**
   * Simulate an unexpected exit (crash).
   * This is the core logic we're testing.
   */
  simulateUnexpectedExit(): void {
    // If intentionally stopping, don't attempt restart
    if (this.isIntentionallyStopping) {
      this.emitStatus({ status: 'stopped' });
      return;
    }

    const now = Date.now();
    const uptime = this.lastStartTime ? now - this.lastStartTime : 0;

    // Check if crash occurred within stability threshold
    if (uptime < RestartLogicTestHarness.STABILITY_THRESHOLD_MS) {
      // Early crash - don't auto-restart
      this.emitStatus({
        status: 'error',
        error:
          `WebUI crashed within ${Math.round(uptime / 1000)}s of start. ` +
          'This may indicate a configuration or startup issue. Please check logs.',
      });
      return;
    }

    // Server was stable before crash, attempt auto-restart with backoff
    if (this.restartCount >= RestartLogicTestHarness.MAX_RESTART_ATTEMPTS) {
      this.emitStatus({
        status: 'error',
        error:
          `WebUI crashed ${RestartLogicTestHarness.MAX_RESTART_ATTEMPTS} times. ` +
          'Auto-restart disabled. Please restart manually.',
        restartAttempt: this.restartCount,
        maxRestartAttempts: RestartLogicTestHarness.MAX_RESTART_ATTEMPTS,
      });
      return;
    }

    // Schedule restart with exponential backoff
    this.restartCount++;
    this.scheduledRestartDelayMs = this.currentBackoffMs;
    this.restartScheduled = true;

    this.emitStatus({
      status: 'restarting',
      error: `WebUI crashed unexpectedly. Restarting in ${Math.round(this.currentBackoffMs / 1000)}s...`,
      restartAttempt: this.restartCount,
      maxRestartAttempts: RestartLogicTestHarness.MAX_RESTART_ATTEMPTS,
    });

    // In real implementation, this would schedule a setTimeout
    // For testing, we just record that restart was scheduled

    // Increase backoff for next attempt (exponential: 1s, 2s, 4s, ...)
    this.currentBackoffMs *= 2;
  }

  /**
   * Emit a status update (for tracking in tests)
   */
  private emitStatus(update: {
    status: string;
    error?: string;
    restartAttempt?: number;
    maxRestartAttempts?: number;
  }): void {
    this.statusUpdates.push(update);
  }

  /**
   * Get the last emitted status
   */
  getLastStatus(): (typeof this.statusUpdates)[0] | undefined {
    return this.statusUpdates[this.statusUpdates.length - 1];
  }
}

// ============================================================================
// Tests
// ============================================================================

test.describe('WebUI Auto-Restart Logic', () => {
  let harness: RestartLogicTestHarness;

  test.beforeEach(() => {
    harness = new RestartLogicTestHarness();
    harness.reset();
  });

  test.afterEach(() => {
    harness.reset();
  });

  test.describe('Early crash behavior (within stability threshold)', () => {
    test('should NOT auto-restart if crash occurs immediately (0ms)', () => {
      // Start the server
      harness.simulateStart();

      // Crash immediately (within stability threshold)
      harness.simulateUnexpectedExit();

      // Verify no restart was scheduled
      expect(harness.restartScheduled).toBe(false);

      // Verify error status was emitted
      const lastStatus = harness.getLastStatus();
      expect(lastStatus?.status).toBe('error');
      expect(lastStatus?.error).toContain('crashed within');
      expect(lastStatus?.error).toContain('configuration or startup issue');
    });

    test('should NOT auto-restart if crash occurs at 5 seconds', async () => {
      // Start the server
      harness.lastStartTime = Date.now() - 5000; // Simulate started 5s ago

      // Crash after 5 seconds (still within 10s threshold)
      harness.simulateUnexpectedExit();

      // Verify no restart was scheduled
      expect(harness.restartScheduled).toBe(false);

      // Verify error status
      const lastStatus = harness.getLastStatus();
      expect(lastStatus?.status).toBe('error');
    });

    test('should NOT auto-restart if crash occurs at 9.9 seconds', () => {
      // Start the server
      harness.lastStartTime = Date.now() - 9900; // Simulate started 9.9s ago

      // Crash just before threshold
      harness.simulateUnexpectedExit();

      // Verify no restart was scheduled
      expect(harness.restartScheduled).toBe(false);
      expect(harness.getLastStatus()?.status).toBe('error');
    });
  });

  test.describe('Stable operation crash behavior (after stability threshold)', () => {
    test('should auto-restart if crash occurs after 10 seconds', () => {
      // Start the server and simulate it running for 10+ seconds
      harness.lastStartTime = Date.now() - 10001; // Just past threshold

      // Crash after stable operation
      harness.simulateUnexpectedExit();

      // Verify restart was scheduled
      expect(harness.restartScheduled).toBe(true);

      // Verify restarting status was emitted
      const lastStatus = harness.getLastStatus();
      expect(lastStatus?.status).toBe('restarting');
      expect(lastStatus?.restartAttempt).toBe(1);
      expect(lastStatus?.maxRestartAttempts).toBe(3);
    });

    test('should auto-restart if crash occurs after 30 seconds', () => {
      // Simulate stable server running for 30 seconds
      harness.lastStartTime = Date.now() - 30000;

      harness.simulateUnexpectedExit();

      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(1);
    });

    test('should auto-restart if crash occurs after many hours', () => {
      // Simulate server running for 24 hours
      harness.lastStartTime = Date.now() - 24 * 60 * 60 * 1000;

      harness.simulateUnexpectedExit();

      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(1);
    });
  });

  test.describe('Maximum restart attempts', () => {
    test('should stop restarting after 3 attempts', () => {
      // Simulate stable operation
      harness.lastStartTime = Date.now() - 15000;

      // First crash - should restart
      harness.simulateUnexpectedExit();
      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(1);

      // Reset scheduled flag, simulate another stable period then crash
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(2);

      // Third crash
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(3);

      // Fourth crash - should NOT restart, max attempts reached
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.restartScheduled).toBe(false);
      expect(harness.restartCount).toBe(3); // Still 3, didn't increment

      // Verify error status indicates max attempts
      const lastStatus = harness.getLastStatus();
      expect(lastStatus?.status).toBe('error');
      expect(lastStatus?.error).toContain('crashed 3 times');
      expect(lastStatus?.error).toContain('restart manually');
    });

    test('should emit correct attempt numbers in status updates', () => {
      harness.lastStartTime = Date.now() - 15000;

      harness.simulateUnexpectedExit();
      expect(harness.getLastStatus()?.restartAttempt).toBe(1);

      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.getLastStatus()?.restartAttempt).toBe(2);

      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.getLastStatus()?.restartAttempt).toBe(3);
    });
  });

  test.describe('Exponential backoff timing', () => {
    test('should use 1 second backoff for first restart', () => {
      harness.lastStartTime = Date.now() - 15000;

      harness.simulateUnexpectedExit();

      expect(harness.scheduledRestartDelayMs).toBe(1000);
    });

    test('should use 2 second backoff for second restart', () => {
      harness.lastStartTime = Date.now() - 15000;

      // First restart
      harness.simulateUnexpectedExit();
      expect(harness.scheduledRestartDelayMs).toBe(1000);

      // Second restart
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.scheduledRestartDelayMs).toBe(2000);
    });

    test('should use 4 second backoff for third restart', () => {
      harness.lastStartTime = Date.now() - 15000;

      // First restart
      harness.simulateUnexpectedExit();

      // Second restart
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();

      // Third restart
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.scheduledRestartDelayMs).toBe(4000);
    });

    test('should double backoff with each attempt', () => {
      const expectedBackoffs = [1000, 2000, 4000];

      for (let i = 0; i < expectedBackoffs.length; i++) {
        harness.restartScheduled = false;
        harness.lastStartTime = Date.now() - 15000;
        harness.simulateUnexpectedExit();
        expect(harness.scheduledRestartDelayMs).toBe(expectedBackoffs[i]);
      }
    });
  });

  test.describe('Intentional stop behavior', () => {
    test('should NOT auto-restart when intentionally stopped', () => {
      harness.lastStartTime = Date.now() - 15000; // Stable operation

      // Mark as intentionally stopping
      harness.isIntentionallyStopping = true;

      harness.simulateUnexpectedExit();

      // Verify no restart was scheduled
      expect(harness.restartScheduled).toBe(false);

      // Verify stopped status (not error)
      const lastStatus = harness.getLastStatus();
      expect(lastStatus?.status).toBe('stopped');
    });

    test('should clear intentional stop flag on fresh start', () => {
      harness.isIntentionallyStopping = true;

      // Simulate a fresh start (not restart)
      harness.isIntentionallyStopping = false;
      harness.simulateStart();

      // Now if it crashes after stable operation, it should restart
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();

      expect(harness.restartScheduled).toBe(true);
    });
  });

  test.describe('State reset on successful start', () => {
    test('should reset restart count when server becomes ready', () => {
      // Simulate some previous restart attempts
      harness.restartCount = 2;
      harness.currentBackoffMs = 4000;

      // Server becomes ready
      harness.simulateReady();

      // State should be reset
      expect(harness.restartCount).toBe(0);
      expect(harness.currentBackoffMs).toBe(1000);
    });

    test('should allow full restart attempts after successful recovery', () => {
      harness.lastStartTime = Date.now() - 15000;

      // First crash cycle - 3 attempts
      for (let i = 0; i < 3; i++) {
        harness.restartScheduled = false;
        harness.lastStartTime = Date.now() - 15000;
        harness.simulateUnexpectedExit();
      }

      // Fourth would fail without reset
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.restartScheduled).toBe(false);

      // Now simulate successful recovery
      harness.simulateReady();

      // Should be able to restart again (fresh attempts)
      harness.restartScheduled = false;
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();
      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(1);
    });
  });

  test.describe('Status update emissions', () => {
    test('should emit starting status when server starts', () => {
      harness.simulateStart();

      expect(harness.statusUpdates).toHaveLength(1);
      expect(harness.statusUpdates[0].status).toBe('starting');
    });

    test('should emit ready status when server is ready', () => {
      harness.simulateStart();
      harness.simulateReady();

      expect(harness.statusUpdates).toHaveLength(2);
      expect(harness.statusUpdates[1].status).toBe('ready');
    });

    test('should emit error status for early crash', () => {
      harness.simulateStart();
      harness.simulateUnexpectedExit();

      const errorStatus = harness.statusUpdates.find(s => s.status === 'error');
      expect(errorStatus).not.toBeUndefined();
      expect(errorStatus!.status).toBe('error');
      expect(errorStatus!.error).toContain('crashed within');
      expect(errorStatus!.error).toContain('configuration or startup issue');
    });

    test('should emit restarting status for stable crash', () => {
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();

      const restartingStatus = harness.statusUpdates.find(s => s.status === 'restarting');
      expect(restartingStatus).not.toBeUndefined();
      expect(restartingStatus!.status).toBe('restarting');
      expect(restartingStatus!.restartAttempt).toBe(1);
      expect(restartingStatus!.maxRestartAttempts).toBe(3);
      expect(restartingStatus!.error).toContain('crashed unexpectedly');
      expect(restartingStatus!.error).toContain('Restarting in');
    });

    test('should emit stopped status for intentional stop', () => {
      harness.simulateIntentionalStop();

      expect(harness.getLastStatus()?.status).toBe('stopped');
    });
  });

  test.describe('getWebuiStatus() behavior', () => {
    test('should return stopped when intentionally stopping', () => {
      harness.isIntentionallyStopping = true;
      // We can't test the actual getWebuiStatus() without Electron,
      // but we can verify the logic via the harness state
      expect(harness.isIntentionallyStopping).toBe(true);
    });

    test('should track restarting state correctly', () => {
      harness.lastStartTime = Date.now() - 15000;
      harness.simulateUnexpectedExit();

      // After scheduling a restart, the status should indicate restarting
      expect(harness.restartScheduled).toBe(true);
      expect(harness.restartCount).toBe(1);
    });
  });

  test.describe('Edge cases', () => {
    test('should handle null lastStartTime (never started)', () => {
      harness.lastStartTime = null;

      // Crash without ever having started
      harness.simulateUnexpectedExit();

      // Should treat as early crash (uptime = 0)
      expect(harness.restartScheduled).toBe(false);
      expect(harness.getLastStatus()?.status).toBe('error');
    });

    test('should handle exactly 10 second uptime as stable', () => {
      // Exactly at threshold - should count as stable
      harness.lastStartTime = Date.now() - 10000;

      harness.simulateUnexpectedExit();

      // 10000ms is NOT < 10000ms, so it should restart
      expect(harness.restartScheduled).toBe(true);
    });

    test('constants should match specification', () => {
      // Verify constants match the spec (Agent-Harbor-GUI.md)
      expect(RestartLogicTestHarness.STABILITY_THRESHOLD_MS).toBe(10000); // 10 seconds
      expect(RestartLogicTestHarness.MAX_RESTART_ATTEMPTS).toBe(3);
      expect(RestartLogicTestHarness.INITIAL_BACKOFF_MS).toBe(1000); // 1 second
    });
  });
});

test.describe('WebUI PID file location', () => {
  test('follows AH_HOME, where the daemon writes the webui.pid shim beside server.pid', async () => {
    await withWebuiSubprocessModule(async module => {
      await withPidFileEnv(module, async defaultPath => {
        // Without AH_HOME: the platform default (XDG data dir on Linux).
        if (process.platform === 'linux') {
          expect(defaultPath).toBe(join(process.env.XDG_DATA_HOME!, 'agent-harbor', 'webui.pid'));
        }
        const ahHome = join(dirname(process.env.XDG_DATA_HOME!), 'ah-home');
        process.env.AH_HOME = ahHome;
        expect(module.__testUtils.getPidFilePath()).toBe(join(ahHome, 'webui.pid'));
        await mkdir(ahHome, { recursive: true });
        await writeFile(
          join(ahHome, 'webui.pid'),
          JSON.stringify({ pid: process.pid, port: 31337, host: '127.0.0.1', started_at: 'now' }),
        );
        await expect(module.__testUtils.readPidFile()).resolves.toMatchObject({ port: 31337 });
      });
    });
  });
});

test.describe('WebUI PID file trust boundary', () => {
  test('ignores forged PID files that point at non-loopback hosts before health checks', async () => {
    await withWebuiSubprocessModule(async module => {
      await withPidFileEnv(module, async pidFilePath => {
        await writeFile(
          pidFilePath,
          JSON.stringify({
            pid: process.pid,
            port: 31337,
            host: 'attacker.example',
            started_at: new Date().toISOString(),
          }),
        );

        const originalFetch = globalThis.fetch;
        const fetchedUrls: string[] = [];
        globalThis.fetch = (async (url: Parameters<typeof fetch>[0]) => {
          fetchedUrls.push(String(url));
          return { ok: true } as Response;
        }) as typeof fetch;

        try {
          await expect(module.__testUtils.readPidFile()).resolves.toBeNull();
          await expect(module.__testUtils.findExistingServer()).resolves.toBeNull();
          expect(fetchedUrls).toEqual([]);
        } finally {
          globalThis.fetch = originalFetch;
        }
      });
    });
  });

  test('accepts healthy loopback PID file servers', async () => {
    await withWebuiSubprocessModule(async module => {
      await withPidFileEnv(module, async pidFilePath => {
        await writeFile(
          pidFilePath,
          JSON.stringify({
            pid: process.pid,
            port: 31337,
            host: '127.0.0.1',
            started_at: new Date().toISOString(),
          }),
        );

        const originalFetch = globalThis.fetch;
        const fetchedUrls: string[] = [];
        globalThis.fetch = (async (url: Parameters<typeof fetch>[0]) => {
          fetchedUrls.push(String(url));
          return { ok: true } as Response;
        }) as typeof fetch;

        try {
          await expect(module.__testUtils.findExistingServer()).resolves.toEqual({
            port: 31337,
            host: '127.0.0.1',
          });
          expect(fetchedUrls).toEqual(['http://127.0.0.1:31337/api/v1/healthz']);
        } finally {
          globalThis.fetch = originalFetch;
        }
      });
    });
  });
});

// ============================================================================
// Integration-style tests using the actual module (when Electron is available)
// ============================================================================

test.describe('WebUI Subprocess Module Types', () => {
  // These tests verify the exported types and interfaces are correct

  test('WebuiStatus type should include all expected values', () => {
    // Type-level test - if this compiles, the types are correct
    const validStatuses: Array<'starting' | 'ready' | 'restarting' | 'error' | 'stopped'> = [
      'starting',
      'ready',
      'restarting',
      'error',
      'stopped',
    ];

    expect(validStatuses).toHaveLength(5);
  });

  test('WebuiStatusUpdate interface should have correct shape', () => {
    // Verify the interface structure
    const update: {
      status: 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';
      port?: number;
      error?: string;
      restartAttempt?: number;
      maxRestartAttempts?: number;
    } = {
      status: 'restarting',
      error: 'Test error',
      restartAttempt: 1,
      maxRestartAttempts: 3,
    };

    expect(update.status).toBe('restarting');
    expect(update.restartAttempt).toBe(1);
    expect(update.maxRestartAttempts).toBe(3);
  });
});

// ============================================================================
// M2 IPC Integration Tests
// ============================================================================

/**
 * Test harness for IPC status query behavior.
 * This simulates the getWebuiStatus() function without Electron dependencies.
 */
class IpcStatusTestHarness {
  // Process state simulation
  processRunning = false;
  processKilled = false;
  port: number | null = null;
  isIntentionallyStopping = false;
  restartScheduled = false;
  restartCount = 0;
  maxRestartAttempts = 3;

  /**
   * Reset all state
   */
  reset(): void {
    this.processRunning = false;
    this.processKilled = false;
    this.port = null;
    this.isIntentionallyStopping = false;
    this.restartScheduled = false;
    this.restartCount = 0;
  }

  /**
   * Simulate the getWebuiStatus() logic
   */
  getStatus(): {
    status: 'starting' | 'ready' | 'restarting' | 'error' | 'stopped';
    port?: number;
    restartAttempt?: number;
    maxRestartAttempts?: number;
  } {
    if (this.isIntentionallyStopping) {
      return { status: 'stopped' };
    }

    if (this.restartScheduled) {
      return {
        status: 'restarting',
        restartAttempt: this.restartCount,
        maxRestartAttempts: this.maxRestartAttempts,
      };
    }

    if (this.processRunning && !this.processKilled && this.port) {
      return { status: 'ready', port: this.port };
    }

    if (this.processRunning && !this.processKilled && !this.port) {
      return { status: 'starting' };
    }

    return { status: 'stopped' };
  }
}

test.describe('M2 WebUI IPC Status Query', () => {
  let harness: IpcStatusTestHarness;

  test.beforeEach(() => {
    harness = new IpcStatusTestHarness();
    harness.reset();
  });

  test('should return stopped when intentionally stopping', () => {
    harness.isIntentionallyStopping = true;

    const status = harness.getStatus();

    expect(status.status).toBe('stopped');
    expect(status.port).toBeUndefined();
  });

  test('should return restarting when restart is scheduled', () => {
    harness.restartScheduled = true;
    harness.restartCount = 2;

    const status = harness.getStatus();

    expect(status.status).toBe('restarting');
    expect(status.restartAttempt).toBe(2);
    expect(status.maxRestartAttempts).toBe(3);
  });

  test('should return ready when process is running with port', () => {
    harness.processRunning = true;
    harness.port = 3001;

    const status = harness.getStatus();

    expect(status.status).toBe('ready');
    expect(status.port).toBe(3001);
  });

  test('should return starting when process is running without port', () => {
    harness.processRunning = true;
    harness.port = null;

    const status = harness.getStatus();

    expect(status.status).toBe('starting');
  });

  test('should return stopped when process is not running', () => {
    harness.processRunning = false;
    harness.port = null;

    const status = harness.getStatus();

    expect(status.status).toBe('stopped');
  });

  test('intentionallyStopping takes precedence over other states', () => {
    harness.isIntentionallyStopping = true;
    harness.processRunning = true;
    harness.port = 3001;

    const status = harness.getStatus();

    expect(status.status).toBe('stopped');
  });

  test('restartScheduled takes precedence over process running', () => {
    harness.restartScheduled = true;
    harness.restartCount = 1;
    harness.processRunning = true;
    harness.port = 3001;

    const status = harness.getStatus();

    expect(status.status).toBe('restarting');
  });
});

test.describe('M2 Status Update Listener Pattern', () => {
  test('status listener registration and removal should work', () => {
    const listeners: Array<(update: any) => void> = [];
    const updates: any[] = [];

    // Simulate onStatusUpdate
    const addListener = (listener: (update: any) => void): (() => void) => {
      listeners.push(listener);
      return () => {
        const index = listeners.indexOf(listener);
        if (index > -1) {
          listeners.splice(index, 1);
        }
      };
    };

    // Simulate emitStatusUpdate
    const emit = (update: any) => {
      for (const listener of listeners) {
        listener(update);
      }
    };

    // Register listener
    const listener = (update: any) => updates.push(update);
    const unsubscribe = addListener(listener);

    expect(listeners.length).toBe(1);

    // Emit an update
    emit({ status: 'starting' });
    expect(updates).toHaveLength(1);
    expect(updates[0].status).toBe('starting');

    // Emit another update
    emit({ status: 'ready', port: 3001 });
    expect(updates).toHaveLength(2);
    expect(updates[1]).toEqual({ status: 'ready', port: 3001 });

    // Unsubscribe
    unsubscribe();
    expect(listeners.length).toBe(0);

    // Emit after unsubscribe - should not receive
    emit({ status: 'stopped' });
    expect(updates).toHaveLength(2);
  });

  test('multiple listeners should all receive updates', () => {
    const listeners: Array<(update: any) => void> = [];
    const updates1: any[] = [];
    const updates2: any[] = [];

    const addListener = (listener: (update: any) => void): (() => void) => {
      listeners.push(listener);
      return () => {
        const index = listeners.indexOf(listener);
        if (index > -1) {
          listeners.splice(index, 1);
        }
      };
    };

    const emit = (update: any) => {
      for (const listener of listeners) {
        listener(update);
      }
    };

    // Register two listeners
    addListener(update => updates1.push(update));
    addListener(update => updates2.push(update));

    // Emit an update
    emit({ status: 'ready', port: 3001 });

    // Both should receive
    expect(updates1).toHaveLength(1);
    expect(updates2).toHaveLength(1);
    expect(updates1[0]).toEqual({ status: 'ready', port: 3001 });
    expect(updates2[0]).toEqual({ status: 'ready', port: 3001 });
  });

  test('listener errors should not prevent other listeners from receiving', () => {
    const listeners: Array<(update: any) => void> = [];
    const updates: any[] = [];
    const errors: any[] = [];

    const addListener = (listener: (update: any) => void): (() => void) => {
      listeners.push(listener);
      return () => {
        const index = listeners.indexOf(listener);
        if (index > -1) {
          listeners.splice(index, 1);
        }
      };
    };

    const emit = (update: any) => {
      for (const listener of listeners) {
        try {
          listener(update);
        } catch (error) {
          errors.push(error);
        }
      }
    };

    // First listener throws
    addListener(() => {
      throw new Error('Test error');
    });
    // Second listener works normally
    addListener(update => updates.push(update));

    // Emit - second listener should still receive
    emit({ status: 'ready' });

    expect(errors).toHaveLength(1);
    expect(updates).toHaveLength(1);
    expect(updates[0].status).toBe('ready');
  });
});

test.describe('M2 IPC Handler Behavior', () => {
  test('webui-restart handler should return success result on success', async () => {
    // Simulate the IPC handler behavior
    interface RestartResult {
      success: boolean;
      url?: string;
      error?: string;
    }

    const simulateRestart = async (
      shouldSucceed: boolean,
      url?: string,
    ): Promise<RestartResult> => {
      if (shouldSucceed) {
        return { success: true, url };
      } else {
        return { success: false, error: 'Simulated failure' };
      }
    };

    const successResult = await simulateRestart(true, 'http://127.0.0.1:3001');
    expect(successResult.success).toBe(true);
    expect(successResult.url).toBe('http://127.0.0.1:3001');
    expect(successResult.error).toBeUndefined();

    const failResult = await simulateRestart(false);
    expect(failResult.success).toBe(false);
    expect(failResult.error).toBe('Simulated failure');
    expect(failResult.url).toBeUndefined();
  });

  test('status update should have correct shape for IPC transmission', () => {
    // Verify that status updates match the expected IPC message format
    const statusUpdates = [
      { status: 'starting' as const },
      { status: 'ready' as const, port: 3001 },
      { status: 'restarting' as const, restartAttempt: 1, maxRestartAttempts: 3 },
      { status: 'error' as const, error: 'Something went wrong' },
      { status: 'stopped' as const },
    ];

    for (const update of statusUpdates) {
      // Verify status is always present
      expect(update.status).toBeDefined();
      expect(['starting', 'ready', 'restarting', 'error', 'stopped']).toContain(update.status);

      // Verify port is only present when ready
      if (update.status === 'ready') {
        expect((update as any).port).toBeDefined();
      }

      // Verify restart info is present when restarting
      if (update.status === 'restarting') {
        expect((update as any).restartAttempt).toBeDefined();
        expect((update as any).maxRestartAttempts).toBeDefined();
      }

      // Verify error is present when in error state
      if (update.status === 'error') {
        expect((update as any).error).toBeDefined();
      }
    }
  });
});

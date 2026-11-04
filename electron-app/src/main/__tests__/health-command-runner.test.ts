/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the Health page's production command runner (M9,
 * `src/main/health/command-runner.ts`): stdout is capped, stderr is discarded, a killed
 * child ends, and a missing binary is reported rather than thrown.
 *
 * No mocks: each test spawns the Node executable itself with a small inline script, so
 * the pipes, the signal and the spawn error are the real ones. The controller tests
 * (`health.test.ts`) use a scripted runner for the contract; this file covers the seam.
 */

import { expect, test } from '@playwright/test';

import { HEALTH_MAX_STDOUT_BYTES, spawnHealthCommand } from '../health/command-runner';

const NODE = process.execPath;

test.describe('HLTH-AREQ3 health command runner', () => {
  test('stdout is kept up to the cap, and the child still finishes', async () => {
    const script = `process.stdout.write('x'.repeat(${HEALTH_MAX_STDOUT_BYTES * 2}))`;
    const running = spawnHealthCommand(NODE, ['-e', script]);
    const result = await running.done;
    expect(result.kind).toBe('exited');
    if (result.kind !== 'exited') return;
    expect(result.code).toBe(0);
    expect(result.stdout.length).toBeGreaterThan(0);
    expect(result.stdout.length).toBeLessThanOrEqual(HEALTH_MAX_STDOUT_BYTES);
  });

  test('stderr is discarded: a diagnostic never reaches the result', async () => {
    const script = `process.stderr.write('invented-stderr-diagnostic /tmp/invented.pem'); process.stdout.write('{"ok":1}')`;
    const result = await spawnHealthCommand(NODE, ['-e', script]).done;
    expect(result).toEqual({ kind: 'exited', code: 0, stdout: '{"ok":1}' });
    expect(JSON.stringify(result)).not.toContain('invented-stderr-diagnostic');
  });

  test('kill ends a child that would otherwise run on', async () => {
    const running = spawnHealthCommand(NODE, ['-e', 'setInterval(() => {}, 1000)']);
    running.kill();
    const result = await running.done;
    expect(result.kind).toBe('exited');
    if (result.kind !== 'exited') return;
    // A child killed by a signal has no exit code.
    expect(result.code).toBeNull();
  });

  test('a binary that does not exist is reported as spawn-failed, not thrown', async () => {
    const result = await spawnHealthCommand('/nonexistent/invented/ah', ['health']).done;
    expect(result.kind).toBe('spawn-failed');
  });
});

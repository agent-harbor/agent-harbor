/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { StartingPointMaintenanceStatus } from '../StartingPointMaintenanceStatus';
import type { TaskDetailsStartingPointMaintenanceVM } from '../../../viewmodel/task-details-starting-point-maintenance-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function baseStatus(
  overrides?: Partial<TaskDetailsStartingPointMaintenanceVM>,
): TaskDetailsStartingPointMaintenanceVM {
  return {
    kind: 'starting-point-maintenance-status',
    title: 'Starting point build',
    repoUrl: 'https://github.com/agent-harbor/core.git',
    refName: 'refs/heads/main',
    isInFlight: false,
    outcome: 'built',
    stateLabel: 'built',
    resolvedSourceCommit: 'commit-1',
    selectedArtifactIdentity: 'artifact:current',
    message: 'Layer-4 artifact built',
    completedAt: '2026-07-05T10:02:00Z',
    ...overrides,
  };
}

describe('StartingPointMaintenanceStatus', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders in-flight build status', () => {
    const status = baseStatus({
      isInFlight: true,
      stateLabel: 'building',
      startedAt: '2026-07-05T10:00:00Z',
    });
    const logPath = writeTestLog(
      'starting-point-maintenance-render-in-flight',
      JSON.stringify(status),
    );

    render(() => <StartingPointMaintenanceStatus status={status} />);

    expect(
      screen.getByTestId('task-details-starting-point-maintenance-status'),
      `log: ${logPath}`,
    ).toBeTruthy();
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-state').textContent,
      `log: ${logPath}`,
    ).toBe('building');
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-selected-artifact').textContent,
      `log: ${logPath}`,
    ).toBe('artifact:current');
  });

  it('renders completed artifact status', () => {
    const status = baseStatus({
      outcome: 'already-current',
      stateLabel: 'current',
      selectedArtifactIdentity: 'artifact:cached',
    });
    const logPath = writeTestLog(
      'starting-point-maintenance-render-artifact',
      JSON.stringify(status),
    );

    render(() => <StartingPointMaintenanceStatus status={status} />);

    expect(
      screen.getByTestId('task-details-starting-point-maintenance-state').textContent,
      `log: ${logPath}`,
    ).toBe('current');
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-selected-artifact').textContent,
      `log: ${logPath}`,
    ).toBe('artifact:cached');
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-commit').textContent,
      `log: ${logPath}`,
    ).toBe('commit-1');
  });

  it('renders backoff status with previous artifact and retry metadata', () => {
    const status = baseStatus({
      outcome: 'backing-off',
      stateLabel: 'backing off',
      previousArtifactIdentity: 'artifact:last-good',
      consecutiveFailures: 3,
      nextRetryAt: '2026-07-05T10:10:00Z',
      message: 'Layer-4 build failed; retry scheduled',
    });
    delete status.selectedArtifactIdentity;
    const logPath = writeTestLog(
      'starting-point-maintenance-render-backoff',
      JSON.stringify(status),
    );

    render(() => <StartingPointMaintenanceStatus status={status} />);

    expect(
      screen.getByTestId('task-details-starting-point-maintenance-state').textContent,
      `log: ${logPath}`,
    ).toBe('backing off');
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-previous-artifact').textContent,
      `log: ${logPath}`,
    ).toBe('artifact:last-good');
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-failures').textContent,
      `log: ${logPath}`,
    ).toBe('3 failures');
    expect(
      screen.getByTestId('task-details-starting-point-maintenance-next-retry').textContent,
      `log: ${logPath}`,
    ).toBe('retry 2026-07-05T10:10:00Z');
  });

  it('does not render when no maintenance status exists', () => {
    const logPath = writeTestLog('starting-point-maintenance-render-null', 'status=null');

    render(() => <StartingPointMaintenanceStatus status={null} />);

    expect(
      screen.queryByTestId('task-details-starting-point-maintenance-status'),
      `log: ${logPath}`,
    ).toBeNull();
  });
});

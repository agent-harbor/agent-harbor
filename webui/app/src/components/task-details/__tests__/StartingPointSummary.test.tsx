/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { StartingPointSummary } from '../StartingPointSummary';
import type { TaskDetailsStartingPointSummaryVM } from '../../../viewmodel/task-details-starting-point-summary-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

describe('StartingPointSummary', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders selected starting-point id, selected artifact identity, and fallback reason', () => {
    const summary: TaskDetailsStartingPointSummaryVM = {
      kind: 'starting-point-summary',
      title: 'Starting point',
      selectionKind: 'image-backed',
      snapshotKind: 'starting-point-image',
      startingPointId: 'sp-m66-layer4-clean',
      selectedArtifactIdentity: 'sha256:m66-layer4-selected',
      fallbackReason: 'clean launch reused the tracked branch Layer-4 artifact',
    };
    const logPath = writeTestLog('starting-point-summary-rendered', JSON.stringify(summary));

    render(() => <StartingPointSummary summary={summary} />);

    expect(
      screen.getByTestId('task-details-starting-point-summary'),
      `log: ${logPath}`,
    ).toBeTruthy();
    expect(
      screen.getByTestId('task-details-selected-starting-point-id').textContent,
      `log: ${logPath}`,
    ).toBe('sp-m66-layer4-clean');
    expect(
      screen.getByTestId('task-details-selected-artifact-identity').textContent,
      `log: ${logPath}`,
    ).toBe('sha256:m66-layer4-selected');
    expect(
      screen.getByTestId('task-details-starting-point-fallback-reason').textContent,
      `log: ${logPath}`,
    ).toBe('clean launch reused the tracked branch Layer-4 artifact');
  });

  it('renders fallback-only metadata without id or artifact elements', () => {
    const summary: TaskDetailsStartingPointSummaryVM = {
      kind: 'starting-point-summary',
      title: 'Starting point',
      fallbackReason: 'no compatible image artifact was available',
    };
    const logPath = writeTestLog(
      'starting-point-summary-fallback-rendered',
      JSON.stringify(summary),
    );

    render(() => <StartingPointSummary summary={summary} />);

    expect(
      screen.getByTestId('task-details-starting-point-summary'),
      `log: ${logPath}`,
    ).toBeTruthy();
    expect(
      screen.getByTestId('task-details-starting-point-fallback-reason').textContent,
      `log: ${logPath}`,
    ).toBe('no compatible image artifact was available');
    expect(
      screen.queryByTestId('task-details-selected-starting-point-id'),
      `log: ${logPath}`,
    ).toBeNull();
    expect(
      screen.queryByTestId('task-details-selected-artifact-identity'),
      `log: ${logPath}`,
    ).toBeNull();
  });

  it('does not render when no summary metadata exists', () => {
    const logPath = writeTestLog('starting-point-summary-empty-rendered', 'summary=null');

    render(() => <StartingPointSummary summary={null} />);

    expect(
      screen.queryByTestId('task-details-starting-point-summary'),
      `log: ${logPath}`,
    ).toBeNull();
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { StartingPointImageGcStatus } from '../StartingPointImageGcStatus';
import type { TaskDetailsStartingPointImageGcVM } from '../../../viewmodel/task-details-starting-point-image-gc-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function baseStatus(
  overrides?: Partial<TaskDetailsStartingPointImageGcVM>,
): TaskDetailsStartingPointImageGcVM {
  return {
    kind: 'starting-point-image-gc-status',
    title: 'Image cleanup',
    stateLabel: 'pending intents',
    tone: 'warning',
    activeImageArtifactCount: 2,
    activeProviderNativeReferenceCount: 2,
    missingProviderNativeReferenceCount: 0,
    unfinishedIntentCount: 1,
    groupLabels: ['oci-image/oci: 2'],
    intentStatus: 'available',
    lastReconciliationStatus: 'not-exposed',
    message: '1 unfinished cloud image intent',
    ...overrides,
  };
}

describe('StartingPointImageGcStatus', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders active image artifact and unfinished intent counts', () => {
    const status = baseStatus();
    const logPath = writeTestLog('starting-point-image-gc-render-risk', JSON.stringify(status));

    render(() => <StartingPointImageGcStatus status={status} />);

    expect(
      screen.getByTestId('task-details-starting-point-image-gc-status'),
      `log: ${logPath}`,
    ).toBeTruthy();
    expect(
      screen.getByTestId('task-details-starting-point-image-gc-state').textContent,
      `log: ${logPath}`,
    ).toBe('pending intents');
    expect(
      screen.getByTestId('task-details-starting-point-image-gc-count').textContent,
      `log: ${logPath}`,
    ).toBe('2 images');
    expect(
      screen.getByTestId('task-details-starting-point-image-gc-intents').textContent,
      `log: ${logPath}`,
    ).toBe('1 intent');
    expect(
      screen.getByTestId('task-details-starting-point-image-gc-group').textContent,
      `log: ${logPath}`,
    ).toBe('oci-image/oci: 2');
  });

  it('renders missing provider refs when present', () => {
    const status = baseStatus({
      stateLabel: 'missing refs',
      tone: 'error',
      missingProviderNativeReferenceCount: 2,
      unfinishedIntentCount: 0,
      message: '2 image artifact records are missing provider-native refs',
    });
    const logPath = writeTestLog(
      'starting-point-image-gc-render-missing-refs',
      JSON.stringify(status),
    );

    render(() => <StartingPointImageGcStatus status={status} />);

    expect(
      screen.getByTestId('task-details-starting-point-image-gc-state').textContent,
      `log: ${logPath}`,
    ).toBe('missing refs');
    expect(
      screen.getByTestId('task-details-starting-point-image-gc-missing-refs').textContent,
      `log: ${logPath}`,
    ).toBe('2 missing refs');
  });

  it('does not render when no status exists', () => {
    const logPath = writeTestLog('starting-point-image-gc-render-null', 'status=null');

    render(() => <StartingPointImageGcStatus status={null} />);

    expect(
      screen.queryByTestId('task-details-starting-point-image-gc-status'),
      `log: ${logPath}`,
    ).toBeNull();
  });
});

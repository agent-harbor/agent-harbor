/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

import type { StartingPointImageGcStatusResponse } from '../../lib/api';
import { buildTaskDetailsStartingPointImageGcStatus } from '../task-details-starting-point-image-gc-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function status(
  overrides?: Partial<StartingPointImageGcStatusResponse>,
): StartingPointImageGcStatusResponse {
  return {
    activeImageArtifactCount: 1,
    activeProviderNativeReferenceCount: 1,
    missingProviderNativeReferenceCount: 0,
    groups: [
      {
        artifactKind: 'oci-image',
        provider: 'oci',
        count: 1,
        providerNativeReferenceCount: 1,
        missingProviderNativeReferenceCount: 0,
        totalSizeBytes: 4096,
        totalActualSizeBytes: 2048,
        totalLogicalSizeBytes: 8192,
        totalCloudStorageCostMicros: 0,
        artifacts: [],
      },
    ],
    intentTracking: {
      status: 'available',
      unfinishedCount: 0,
      malformedCount: 0,
      unfinishedByProvider: [],
      message: null,
    },
    lastReconciliation: {
      status: 'not-exposed',
      message:
        'last startup image reconciliation outcome is logged by ah-cli but not persisted in REST-owned state yet',
    },
    ...overrides,
  };
}

describe('Task Details starting-point image GC VM', () => {
  it('shows tracked state for active provider-native image artifacts', () => {
    const vm = buildTaskDetailsStartingPointImageGcStatus(status());
    const logPath = writeTestLog('starting-point-image-gc-tracked', JSON.stringify(vm));

    expect(vm?.stateLabel, `log: ${logPath}`).toBe('tracked');
    expect(vm?.tone, `log: ${logPath}`).toBe('success');
    expect(vm?.groupLabels, `log: ${logPath}`).toEqual(['oci-image/oci: 1']);
    expect(vm?.lastReconciliationStatus, `log: ${logPath}`).toBe('not-exposed');
  });

  it('prioritizes missing provider-native references as cleanup risk', () => {
    const vm = buildTaskDetailsStartingPointImageGcStatus(
      status({
        activeProviderNativeReferenceCount: 0,
        missingProviderNativeReferenceCount: 1,
        groups: [
          {
            artifactKind: 'cloud-vm-image',
            provider: null,
            count: 1,
            providerNativeReferenceCount: 0,
            missingProviderNativeReferenceCount: 1,
            totalSizeBytes: 0,
            totalActualSizeBytes: 0,
            totalLogicalSizeBytes: 0,
            totalCloudStorageCostMicros: 0,
            artifacts: [],
          },
        ],
      }),
    );
    const logPath = writeTestLog('starting-point-image-gc-missing-ref', JSON.stringify(vm));

    expect(vm?.stateLabel, `log: ${logPath}`).toBe('missing refs');
    expect(vm?.tone, `log: ${logPath}`).toBe('error');
    expect(vm?.groupLabels, `log: ${logPath}`).toEqual(['cloud-vm-image/missing provider: 1']);
  });

  it('shows pending cloud image intents as warning risk', () => {
    const vm = buildTaskDetailsStartingPointImageGcStatus(
      status({
        intentTracking: {
          status: 'available',
          unfinishedCount: 2,
          malformedCount: 0,
          unfinishedByProvider: [
            {
              provider: 'aws-ec2',
              count: 2,
              statuses: [{ status: 'remote-create-in-flight', count: 2 }],
            },
          ],
          message: null,
        },
      }),
    );
    const logPath = writeTestLog('starting-point-image-gc-pending-intents', JSON.stringify(vm));

    expect(vm?.stateLabel, `log: ${logPath}`).toBe('pending intents');
    expect(vm?.tone, `log: ${logPath}`).toBe('warning');
    expect(vm?.unfinishedIntentCount, `log: ${logPath}`).toBe(2);
  });

  it('returns null when status is not loaded yet', () => {
    const vm = buildTaskDetailsStartingPointImageGcStatus(null);
    const logPath = writeTestLog('starting-point-image-gc-null', String(vm));

    expect(vm, `log: ${logPath}`).toBeNull();
  });
});

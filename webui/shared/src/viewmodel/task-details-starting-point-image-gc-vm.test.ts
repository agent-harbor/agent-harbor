/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { StartingPointImageGcStatusResponse } from '@agent-harbor/rest-client';
import { describe, expect, it } from 'vitest';

import { buildTaskDetailsStartingPointImageGcStatus } from './task-details-starting-point-image-gc-vm.js';

function baseStatus(
  lastReconciliation: StartingPointImageGcStatusResponse['lastReconciliation'],
): StartingPointImageGcStatusResponse {
  return {
    activeImageArtifactCount: 0,
    activeProviderNativeReferenceCount: 0,
    missingProviderNativeReferenceCount: 0,
    groups: [],
    intentTracking: {
      status: 'available',
      unfinishedCount: 0,
      malformedCount: 0,
      unfinishedByProvider: [],
      message: null,
    },
    lastReconciliation,
  };
}

describe('buildTaskDetailsStartingPointImageGcStatus', () => {
  it('keeps not-run and succeeded reconciliation status stable', () => {
    const notRun = buildTaskDetailsStartingPointImageGcStatus(
      baseStatus({
        status: 'not-run',
        message: 'startup image reconciliation has not run for this tenant yet',
      }),
    );
    expect(notRun?.stateLabel).toBe('clear');
    expect(notRun?.tone).toBe('success');
    expect(notRun?.lastReconciliationStatus).toBe('not-run');

    const succeeded = buildTaskDetailsStartingPointImageGcStatus(
      baseStatus({
        status: 'succeeded',
        message: 'startup image reconciliation completed successfully',
        staleLocksRemoved: 1,
      }),
    );
    expect(succeeded?.stateLabel).toBe('clear');
    expect(succeeded?.tone).toBe('success');
    expect(succeeded?.lastReconciliationStatus).toBe('succeeded');
  });

  it('surfaces failed and unavailable reconciliation records', () => {
    const failed = buildTaskDetailsStartingPointImageGcStatus(
      baseStatus({
        status: 'failed',
        message: 'startup image reconciliation failed: backend error',
        errorMessage: 'backend error',
      }),
    );
    expect(failed?.stateLabel).toBe('reconcile failed');
    expect(failed?.tone).toBe('error');
    expect(failed?.message).toBe('startup image reconciliation failed: backend error');

    const unavailable = buildTaskDetailsStartingPointImageGcStatus(
      baseStatus({
        status: 'unavailable',
        message: 'startup image reconciliation was unavailable: missing backend',
      }),
    );
    expect(unavailable?.stateLabel).toBe('reconcile unavailable');
    expect(unavailable?.tone).toBe('warning');
  });
});

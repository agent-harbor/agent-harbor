/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The starting point as the activity timeline's first event (the operator,
 * 2026-11-18): the headline, the details the old chips' tooltips carried, and
 * the build and image-cleanup states raised only when pending or failed.
 */

import { describe, expect, it } from 'vitest';

import {
  buildStartingPointEvent,
  shortIdentity,
} from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-event-vm';
import type { TaskDetailsStartingPointImageGcVM } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-image-gc-vm';
import type { TaskDetailsStartingPointMaintenanceVM } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-maintenance-vm';
import type { TaskDetailsStartingPointSummaryVM } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-summary-vm';

const summary: TaskDetailsStartingPointSummaryVM = {
  kind: 'starting-point-summary',
  title: 'Starting point',
  selectionKind: 'image-backed',
  snapshotKind: 'starting-point-image',
  startingPointId: 'sp-core-clean',
  selectedArtifactIdentity: 'sha256:0123456789abcdef0123',
  fallbackReason: 'reused the nearest compatible artifact',
};

const maintenance = (
  over: Partial<TaskDetailsStartingPointMaintenanceVM> = {},
): TaskDetailsStartingPointMaintenanceVM => ({
  kind: 'starting-point-maintenance-status',
  title: 'Starting point build',
  repoUrl: 'https://github.com/agent-harbor/core.git',
  refName: 'refs/heads/main',
  isInFlight: false,
  outcome: 'built',
  stateLabel: 'built',
  resolvedSourceCommit: 'abcdef0123456789',
  ...over,
});

const imageGc = (
  over: Partial<TaskDetailsStartingPointImageGcVM> = {},
): TaskDetailsStartingPointImageGcVM => ({
  kind: 'starting-point-image-gc-status',
  title: 'Image cleanup',
  stateLabel: 'tracked',
  tone: 'success',
  activeImageArtifactCount: 2,
  activeProviderNativeReferenceCount: 2,
  missingProviderNativeReferenceCount: 0,
  unfinishedIntentCount: 0,
  groupLabels: ['oci-image/docker: 2'],
  intentStatus: 'complete',
  lastReconciliationStatus: 'succeeded',
  ...over,
});

describe('the starting point event', () => {
  it('is absent for a session that did not start from a starting point', () => {
    expect(buildStartingPointEvent({ summary: null, maintenance: maintenance() })).toBeNull();
  });

  it('reads "Started from <name> · build <commit> <state> · image <artifact>"', () => {
    const event = buildStartingPointEvent({
      summary,
      maintenance: maintenance(),
      imageGc: imageGc(),
      createdAt: '2026-11-18T09:00:00Z',
    })!;
    expect(event.headline).toBe(
      'Started from sp-core-clean · build abcdef012345 built · image 0123456789ab',
    );
    expect(event.name).toBe('sp-core-clean');
    expect(event.at).toBe('2026-11-18T09:00:00Z');
    // A healthy build and cleanup raise nothing.
    expect(event.alerts).toEqual([]);
  });

  it('keeps what the chips carried in their tooltips as details', () => {
    const event = buildStartingPointEvent({
      summary,
      maintenance: maintenance({ message: 'rebuilt after a push', nextRetryAt: 'soon' }),
      imageGc: imageGc(),
    })!;
    const labels = Object.fromEntries(event.details.map(d => [d.label, d.value]));
    expect(labels['Starting point']).toBe('sp-core-clean');
    expect(labels['Artifact']).toBe('sha256:0123456789abcdef0123');
    expect(labels['Fallback']).toBe('reused the nearest compatible artifact');
    expect(labels['Build']).toBe(
      'https://github.com/agent-harbor/core.git refs/heads/main (built)',
    );
    expect(labels['Build message']).toBe('rebuilt after a push');
    expect(labels['Source commit']).toBe('abcdef0123456789');
    expect(labels['Next retry']).toBe('soon');
    expect(labels['Image cleanup']).toContain('2 active image artifacts');
  });

  it('raises the build only while it is in flight or failing', () => {
    const building = buildStartingPointEvent({
      summary,
      maintenance: maintenance({ isInFlight: true, stateLabel: 'building' }),
    })!;
    expect(building.alerts).toEqual([
      { kind: 'build', tone: 'pending', label: 'Starting point build building' },
    ]);
    const failed = buildStartingPointEvent({
      summary,
      maintenance: maintenance({ outcome: 'failed', stateLabel: 'failed', message: 'no disk' }),
    })!;
    expect(failed.alerts).toEqual([
      { kind: 'build', tone: 'failed', label: 'Starting point build failed', message: 'no disk' },
    ]);
  });

  it('raises the image cleanup only when pending or failed', () => {
    const pending = buildStartingPointEvent({
      summary,
      imageGc: imageGc({ tone: 'warning', stateLabel: 'pending intents', message: '1 unfinished' }),
    })!;
    expect(pending.alerts).toEqual([
      {
        kind: 'image-cleanup',
        tone: 'pending',
        label: 'Image cleanup pending intents',
        message: '1 unfinished',
      },
    ]);
    const failed = buildStartingPointEvent({
      summary,
      imageGc: imageGc({ tone: 'error', stateLabel: 'reconcile failed' }),
    })!;
    expect(failed.alerts[0]).toMatchObject({ kind: 'image-cleanup', tone: 'failed' });
  });

  it('names a snapshot start and leaves the build out when it was not read', () => {
    const event = buildStartingPointEvent({
      summary: {
        kind: 'starting-point-summary',
        title: 'Starting point',
        snapshotKind: 'starting-point',
        startingPointId: 'sp-snap',
      },
    })!;
    expect(event.headline).toBe('Started from sp-snap · snapshot');
  });

  it('shortens long identities for the headline only', () => {
    expect(shortIdentity('sha256:0123456789abcdef')).toBe('0123456789ab');
    expect(shortIdentity('abc')).toBe('abc');
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { StartingPointImageGcStatusResponse } from '@agent-harbor/rest-client';

export interface TaskDetailsStartingPointImageGcVM {
  kind: 'starting-point-image-gc-status';
  title: string;
  stateLabel: string;
  tone: 'success' | 'warning' | 'error';
  activeImageArtifactCount: number;
  activeProviderNativeReferenceCount: number;
  missingProviderNativeReferenceCount: number;
  unfinishedIntentCount: number;
  groupLabels: string[];
  intentStatus: string;
  lastReconciliationStatus: string;
  message?: string;
}

function groupLabels(status: StartingPointImageGcStatusResponse): string[] {
  return status.groups.map(group => {
    const provider = group.provider?.trim() || 'missing provider';
    return `${group.artifactKind}/${provider}: ${group.count}`;
  });
}

function stateFor(
  status: StartingPointImageGcStatusResponse,
): Pick<TaskDetailsStartingPointImageGcVM, 'stateLabel' | 'tone' | 'message'> {
  if (status.intentTracking.status === 'unavailable') {
    return {
      stateLabel: 'intent state unavailable',
      tone: 'error',
      message: status.intentTracking.message ?? 'cloud image intent tracking unavailable',
    };
  }
  if (status.lastReconciliation.status === 'failed') {
    return {
      stateLabel: 'reconcile failed',
      tone: 'error',
      message: status.lastReconciliation.message,
    };
  }
  if (status.lastReconciliation.status === 'unavailable') {
    return {
      stateLabel: 'reconcile unavailable',
      tone: 'warning',
      message: status.lastReconciliation.message,
    };
  }
  if (status.missingProviderNativeReferenceCount > 0) {
    return {
      stateLabel: 'missing refs',
      tone: 'error',
      message: `${status.missingProviderNativeReferenceCount} image artifact records are missing provider-native refs`,
    };
  }
  if (status.intentTracking.unfinishedCount > 0) {
    return {
      stateLabel: 'pending intents',
      tone: 'warning',
      message: `${status.intentTracking.unfinishedCount} unfinished cloud image intent${status.intentTracking.unfinishedCount === 1 ? '' : 's'}`,
    };
  }
  if (status.intentTracking.status === 'partial') {
    return {
      stateLabel: 'partial intent state',
      tone: 'warning',
      message: status.intentTracking.message ?? 'some cloud image intents could not be decoded',
    };
  }
  if (status.activeImageArtifactCount > 0) {
    return {
      stateLabel: 'tracked',
      tone: 'success',
    };
  }
  return {
    stateLabel: 'clear',
    tone: 'success',
  };
}

export function buildTaskDetailsStartingPointImageGcStatus(
  status: StartingPointImageGcStatusResponse | null | undefined,
): TaskDetailsStartingPointImageGcVM | null {
  if (!status) return null;

  const state = stateFor(status);
  const vm: TaskDetailsStartingPointImageGcVM = {
    kind: 'starting-point-image-gc-status',
    title: 'Image cleanup',
    stateLabel: state.stateLabel,
    tone: state.tone,
    activeImageArtifactCount: status.activeImageArtifactCount,
    activeProviderNativeReferenceCount: status.activeProviderNativeReferenceCount,
    missingProviderNativeReferenceCount: status.missingProviderNativeReferenceCount,
    unfinishedIntentCount: status.intentTracking.unfinishedCount,
    groupLabels: groupLabels(status),
    intentStatus: status.intentTracking.status,
    lastReconciliationStatus: status.lastReconciliation.status,
  };
  if (state.message !== undefined) {
    vm.message = state.message;
  }
  return vm;
}

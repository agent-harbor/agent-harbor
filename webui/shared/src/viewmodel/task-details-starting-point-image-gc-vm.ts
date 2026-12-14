/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { StartingPointImageGcStatusResponse } from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

/** The image-cleanup card title and detail label, shared with the starting-point event. */
export function imageCleanupLabel(): string {
  return format(t`Image cleanup`);
}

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
    const provider = group.provider?.trim() || format(t`missing provider`);
    // The artifact kind and provider are machine names; the count is passed
    // as text so it renders exactly as before (no digit grouping).
    const artifactKind = group.artifactKind;
    const count = String(group.count);
    return format(
      t({
        comment:
          'artifactKind: the image artifact kind (oci-image); provider: the cloud provider name; count: how many',
      })`${artifactKind}/${provider}: ${count}`,
    );
  });
}

function stateFor(
  status: StartingPointImageGcStatusResponse,
): Pick<TaskDetailsStartingPointImageGcVM, 'stateLabel' | 'tone' | 'message'> {
  if (status.intentTracking.status === 'unavailable') {
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`intent state unavailable`),
      tone: 'error',
      message: status.intentTracking.message ?? format(t`cloud image intent tracking unavailable`),
    };
  }
  if (status.lastReconciliation.status === 'failed') {
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`reconcile failed`),
      tone: 'error',
      message: status.lastReconciliation.message,
    };
  }
  if (status.lastReconciliation.status === 'unavailable') {
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`reconcile unavailable`),
      tone: 'warning',
      message: status.lastReconciliation.message,
    };
  }
  if (status.missingProviderNativeReferenceCount > 0) {
    const count = status.missingProviderNativeReferenceCount;
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`missing refs`),
      tone: 'error',
      // The English text has always used the plural for every count.
      message: format(
        tn(
          '{$count} image artifact records are missing provider-native refs',
          '{$count} image artifact records are missing provider-native refs',
          { count },
          { comment: 'count: image artifact records without their provider-native reference' },
        ),
      ),
    };
  }
  if (status.intentTracking.unfinishedCount > 0) {
    const count = status.intentTracking.unfinishedCount;
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`pending intents`),
      tone: 'warning',
      message: format(
        tn('{$count} unfinished cloud image intent', '{$count} unfinished cloud image intents', {
          count,
        }),
      ),
    };
  }
  if (status.intentTracking.status === 'partial') {
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`partial intent state`),
      tone: 'warning',
      message:
        status.intentTracking.message ?? format(t`some cloud image intents could not be decoded`),
    };
  }
  if (status.activeImageArtifactCount > 0) {
    return {
      stateLabel: format(t({ ctx: 'image cleanup state' })`tracked`),
      tone: 'success',
    };
  }
  return {
    stateLabel: format(t({ ctx: 'image cleanup state' })`clear`),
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
    title: imageCleanupLabel(),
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

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The starting point as the first event of the task page's activity timeline
 * (the operator, 2026-11-18: "The starting point is a timeline event"). One
 * line says where the session started — "Started from <starting point> · build
 * <commit> <state> · image <artifact>" — and the card's details carry what the
 * status bar's starting-point, build and image-cleanup chips once carried in
 * their tooltips. The branch-maintenance (build) and image-cleanup states are
 * raised only when they matter: a build in flight or failing, an image
 * cleanup that is pending or failed. Pure: built from the session's summary
 * and the two status reads' view models.
 */

import type { TaskDetailsStartingPointImageGcVM } from './task-details-starting-point-image-gc-vm.js';
import type { TaskDetailsStartingPointMaintenanceVM } from './task-details-starting-point-maintenance-vm.js';
import type { TaskDetailsStartingPointSummaryVM } from './task-details-starting-point-summary-vm.js';

/** A state worth raising on the event: a build in flight or failing, a pending or failed cleanup. */
export interface StartingPointEventAlert {
  kind: 'build' | 'image-cleanup';
  tone: 'pending' | 'failed';
  label: string;
  message?: string;
}

export interface StartingPointEventVM {
  kind: 'starting-point-event';
  /** The starting point's name ("Started from <name>"); absent: only "Started from a starting point". */
  name?: string;
  /** The headline's parts after "Started from …": the build and the snapshot or image. */
  parts: string[];
  /** The headline as one line, for the card's title and its copy. */
  headline: string;
  /** What the old chips' tooltips carried, as label/value pairs, for the card's details. */
  details: { label: string; value: string }[];
  /** Raised only when relevant (pending or failed). */
  alerts: StartingPointEventAlert[];
  /** The session's start (ISO), the event's time; absent when unknown. */
  at?: string;
}

/** A long content id or commit, shortened for the headline (the details keep it whole). */
export function shortIdentity(value: string): string {
  const bare = value.replace(/^sha256:/, '');
  return bare.length > 12 ? bare.slice(0, 12) : bare;
}

export interface StartingPointEventInput {
  summary: TaskDetailsStartingPointSummaryVM | null | undefined;
  maintenance?: TaskDetailsStartingPointMaintenanceVM | null | undefined;
  imageGc?: TaskDetailsStartingPointImageGcVM | null | undefined;
  /** The session's `createdAt`. */
  createdAt?: string | null | undefined;
}

/** The starting point's event, or null when the session did not start from one. */
export function buildStartingPointEvent(
  input: StartingPointEventInput,
): StartingPointEventVM | null {
  const summary = input.summary;
  if (!summary) return null;
  const maintenance = input.maintenance ?? undefined;
  const imageGc = input.imageGc ?? undefined;

  const parts: string[] = [];
  if (maintenance) {
    const commit = maintenance.resolvedSourceCommit;
    parts.push(
      `build ${commit ? `${shortIdentity(commit)} ` : ''}${maintenance.stateLabel}`.trim(),
    );
  }
  if (summary.snapshotKind === 'starting-point-image' || summary.selectedArtifactIdentity) {
    parts.push(
      summary.selectedArtifactIdentity
        ? `image ${shortIdentity(summary.selectedArtifactIdentity)}`
        : 'image',
    );
  } else if (summary.snapshotKind === 'starting-point') {
    parts.push('snapshot');
  }

  const name = summary.startingPointId;
  const headline = [`Started from ${name ?? 'a starting point'}`, ...parts].join(' · ');

  const details: { label: string; value: string }[] = [];
  const add = (label: string, value: string | number | undefined) => {
    if (value !== undefined && value !== '') details.push({ label, value: String(value) });
  };
  add('Starting point', summary.startingPointId);
  add('Selection', summary.selectionKind);
  add('Artifact', summary.selectedArtifactIdentity);
  add('Fallback', summary.fallbackReason);
  if (maintenance) {
    add('Build', `${maintenance.repoUrl} ${maintenance.refName} (${maintenance.stateLabel})`);
    add('Build message', maintenance.message);
    add('Source commit', maintenance.resolvedSourceCommit);
    add('Built artifact', maintenance.selectedArtifactIdentity);
    add('Previous artifact', maintenance.previousArtifactIdentity);
    add('Build started', maintenance.startedAt);
    add('Build completed', maintenance.completedAt);
    add('Consecutive failures', maintenance.consecutiveFailures);
    add('Next retry', maintenance.nextRetryAt);
  }
  if (imageGc) {
    add(
      'Image cleanup',
      [
        imageGc.stateLabel,
        `${imageGc.activeImageArtifactCount} active image artifacts`,
        `${imageGc.activeProviderNativeReferenceCount} provider-native refs`,
        imageGc.missingProviderNativeReferenceCount > 0
          ? `${imageGc.missingProviderNativeReferenceCount} missing refs`
          : undefined,
        imageGc.unfinishedIntentCount > 0
          ? `${imageGc.unfinishedIntentCount} unfinished cloud image intents`
          : undefined,
        imageGc.groupLabels.length > 0 ? imageGc.groupLabels.join(', ') : undefined,
        `intent tracking ${imageGc.intentStatus}`,
        `last reconciliation ${imageGc.lastReconciliationStatus}`,
      ]
        .filter(Boolean)
        .join(' · '),
    );
  }

  const alerts: StartingPointEventAlert[] = [];
  if (maintenance) {
    const failed = maintenance.outcome === 'failed' || maintenance.outcome === 'backing-off';
    if (maintenance.isInFlight || failed) {
      const alert: StartingPointEventAlert = {
        kind: 'build',
        tone: failed && !maintenance.isInFlight ? 'failed' : 'pending',
        label: `Starting point build ${maintenance.stateLabel}`,
      };
      if (maintenance.message !== undefined) alert.message = maintenance.message;
      alerts.push(alert);
    }
  }
  if (imageGc && imageGc.tone !== 'success') {
    const alert: StartingPointEventAlert = {
      kind: 'image-cleanup',
      tone: imageGc.tone === 'error' ? 'failed' : 'pending',
      label: `Image cleanup ${imageGc.stateLabel}`,
    };
    if (imageGc.message !== undefined) alert.message = imageGc.message;
    alerts.push(alert);
  }

  const event: StartingPointEventVM = {
    kind: 'starting-point-event',
    parts,
    headline,
    details,
    alerts,
  };
  if (name !== undefined) event.name = name;
  const at = input.createdAt?.trim();
  if (at) event.at = at;
  return event;
}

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

import { format, t, tn } from '../l10n';
import {
  imageCleanupLabel,
  type TaskDetailsStartingPointImageGcVM,
} from './task-details-starting-point-image-gc-vm.js';
import type { TaskDetailsStartingPointMaintenanceVM } from './task-details-starting-point-maintenance-vm.js';
import {
  startingPointLabel,
  type TaskDetailsStartingPointSummaryVM,
} from './task-details-starting-point-summary-vm.js';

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
    const state = maintenance.stateLabel;
    if (commit) {
      const shortCommit = shortIdentity(commit);
      parts.push(
        format(
          t({
            comment:
              'Part of the starting-point headline. shortCommit: an abbreviated commit id; state: the build state (built, failed)',
          })`build ${shortCommit} ${state}`,
        ),
      );
    } else {
      parts.push(
        format(
          t({
            comment: 'Part of the starting-point headline. state: the build state (built, failed)',
          })`build ${state}`,
        ),
      );
    }
  }
  if (summary.snapshotKind === 'starting-point-image' || summary.selectedArtifactIdentity) {
    if (summary.selectedArtifactIdentity) {
      const artifact = shortIdentity(summary.selectedArtifactIdentity);
      parts.push(
        format(
          t({
            comment:
              'Part of the starting-point headline. artifact: an abbreviated image artifact id',
          })`image ${artifact}`,
        ),
      );
    } else {
      parts.push(format(t({ ctx: 'starting point headline' })`image`));
    }
  } else if (summary.snapshotKind === 'starting-point') {
    parts.push(format(t({ ctx: 'starting point headline' })`snapshot`));
  }

  const name = summary.startingPointId;
  const startedFrom =
    name !== undefined
      ? format(t({ comment: 'name: the starting point name' })`Started from ${name}`)
      : format(t`Started from a starting point`);
  const headline = [startedFrom, ...parts].join(' · ');

  const details: { label: string; value: string }[] = [];
  const add = (label: string, value: string | number | undefined) => {
    if (value !== undefined && value !== '') details.push({ label, value: String(value) });
  };
  add(startingPointLabel(), summary.startingPointId);
  add(format(t({ ctx: 'starting point detail' })`Selection`), summary.selectionKind);
  add(format(t({ ctx: 'starting point detail' })`Artifact`), summary.selectedArtifactIdentity);
  add(format(t({ ctx: 'starting point detail' })`Fallback`), summary.fallbackReason);
  if (maintenance) {
    const repoUrl = maintenance.repoUrl;
    const refName = maintenance.refName;
    const state = maintenance.stateLabel;
    add(
      format(t({ ctx: 'starting point detail' })`Build`),
      format(
        t({
          comment:
            'repoUrl: the repository URL; refName: the git ref; state: the build state (built, failed)',
        })`${repoUrl} ${refName} (${state})`,
      ),
    );
    add(format(t`Build message`), maintenance.message);
    add(format(t`Source commit`), maintenance.resolvedSourceCommit);
    add(format(t`Built artifact`), maintenance.selectedArtifactIdentity);
    add(format(t`Previous artifact`), maintenance.previousArtifactIdentity);
    add(format(t`Build started`), maintenance.startedAt);
    add(format(t`Build completed`), maintenance.completedAt);
    add(format(t`Consecutive failures`), maintenance.consecutiveFailures);
    add(format(t`Next retry`), maintenance.nextRetryAt);
  }
  if (imageGc) {
    add(imageCleanupLabel(), imageCleanupSummary(imageGc));
  }

  const alerts: StartingPointEventAlert[] = [];
  if (maintenance) {
    const failed = maintenance.outcome === 'failed' || maintenance.outcome === 'backing-off';
    if (maintenance.isInFlight || failed) {
      const alert: StartingPointEventAlert = {
        kind: 'build',
        tone: failed && !maintenance.isInFlight ? 'failed' : 'pending',
        label: buildAlertLabel(maintenance.stateLabel),
      };
      if (maintenance.message !== undefined) alert.message = maintenance.message;
      alerts.push(alert);
    }
  }
  if (imageGc && imageGc.tone !== 'success') {
    const alert: StartingPointEventAlert = {
      kind: 'image-cleanup',
      tone: imageGc.tone === 'error' ? 'failed' : 'pending',
      label: imageCleanupAlertLabel(imageGc.stateLabel),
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

/** The alert raised for a build in flight or failing. `state`: the build state label. */
function buildAlertLabel(state: string): string {
  return format(
    t({
      comment: 'state: the build state (building, failed, backing off)',
    })`Starting point build ${state}`,
  );
}

/** The alert raised for a pending or failed image cleanup. `state`: the cleanup state label. */
function imageCleanupAlertLabel(state: string): string {
  return format(
    t({
      comment: 'state: the image cleanup state (pending intents, reconcile failed)',
    })`Image cleanup ${state}`,
  );
}

/**
 * The image-cleanup detail value: the state, the counts, the groups and the
 * two machine statuses, joined with " · ". The English texts have always used
 * the plural for every count, so both plural forms read the same in English.
 */
function imageCleanupSummary(imageGc: TaskDetailsStartingPointImageGcVM): string {
  const active = imageGc.activeImageArtifactCount;
  const refs = imageGc.activeProviderNativeReferenceCount;
  const missing = imageGc.missingProviderNativeReferenceCount;
  const unfinished = imageGc.unfinishedIntentCount;
  // The two statuses are the server's machine values, shown as they are.
  const intentStatus = imageGc.intentStatus;
  const reconciliationStatus = imageGc.lastReconciliationStatus;
  return [
    imageGc.stateLabel,
    format(tn('{$active} active image artifacts', '{$active} active image artifacts', { active })),
    format(tn('{$refs} provider-native refs', '{$refs} provider-native refs', { refs })),
    missing > 0
      ? format(tn('{$missing} missing refs', '{$missing} missing refs', { missing }))
      : undefined,
    unfinished > 0
      ? format(
          tn(
            '{$unfinished} unfinished cloud image intents',
            '{$unfinished} unfinished cloud image intents',
            { unfinished },
          ),
        )
      : undefined,
    imageGc.groupLabels.length > 0 ? imageGc.groupLabels.join(', ') : undefined,
    format(
      t({
        comment: 'intentStatus: the intent-tracking status key (available, partial)',
      })`intent tracking ${intentStatus}`,
    ),
    format(
      t({
        comment: 'reconciliationStatus: the last reconciliation status key (succeeded, failed)',
      })`last reconciliation ${reconciliationStatus}`,
    ),
  ]
    .filter(Boolean)
    .join(' · ');
}

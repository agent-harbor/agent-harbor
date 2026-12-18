/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { format, t } from '../l10n';

/** The starting-point card title and detail label, shared with the starting-point event. */
export function startingPointLabel(): string {
  return format(t`Starting point`);
}

type OptionalString = string | null | undefined;

export interface TaskDetailsStartingPointBaseSnapshot {
  kind?: OptionalString;
  id?: OptionalString;
  contentId?: OptionalString;
}

export interface TaskDetailsStartingPointSelection {
  kind?: OptionalString;
  startingPointId?: OptionalString;
  selectedArtifactIdentity?: OptionalString;
  fallbackReason?: OptionalString;
}

export interface TaskDetailsStartingPointSummaryInput {
  baseSnapshot?: TaskDetailsStartingPointBaseSnapshot | null;
  startingPointSelection?: TaskDetailsStartingPointSelection | null;
  startingPointFallbackReason?: OptionalString;
}

export interface TaskDetailsStartingPointSummaryVM {
  kind: 'starting-point-summary';
  selectionKind?: string;
  snapshotKind?: string;
  startingPointId?: string;
  selectedArtifactIdentity?: string;
  fallbackReason?: string;
  title: string;
}

function trimString(value: OptionalString): string | undefined {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

function isStartingPointSnapshotKind(kind: string | undefined): boolean {
  return kind === 'starting-point' || kind === 'starting-point-image';
}

function firstNonEmpty(...values: OptionalString[]): string | undefined {
  for (const value of values) {
    const trimmed = trimString(value);
    if (trimmed) return trimmed;
  }
  return undefined;
}

/**
 * Builds the compact metadata shown in Task Details for the selected starting
 * point. Ordinary snapshot metadata is intentionally ignored; first-class
 * starting-point selection or fallback fields can still produce a summary.
 */
export function buildTaskDetailsStartingPointSummary(
  input: TaskDetailsStartingPointSummaryInput | null | undefined,
): TaskDetailsStartingPointSummaryVM | null {
  if (!input) return null;

  const selection = input.startingPointSelection ?? undefined;
  const baseSnapshot = input.baseSnapshot ?? undefined;
  const selectionKind = trimString(selection?.kind);
  const snapshotKind = trimString(baseSnapshot?.kind);
  const hasStartingPointSnapshot = isStartingPointSnapshotKind(snapshotKind);

  const startingPointId = firstNonEmpty(
    selection?.startingPointId,
    hasStartingPointSnapshot ? baseSnapshot?.id : undefined,
  );
  const selectedArtifactIdentity = firstNonEmpty(
    selection?.selectedArtifactIdentity,
    snapshotKind === 'starting-point-image' ? baseSnapshot?.contentId : undefined,
  );
  const fallbackReason = firstNonEmpty(
    selection?.fallbackReason,
    input.startingPointFallbackReason,
  );

  if (
    !selectionKind &&
    !hasStartingPointSnapshot &&
    !startingPointId &&
    !selectedArtifactIdentity &&
    !fallbackReason
  ) {
    return null;
  }

  const summary: TaskDetailsStartingPointSummaryVM = {
    kind: 'starting-point-summary',
    title: startingPointLabel(),
  };
  if (selectionKind !== undefined) {
    summary.selectionKind = selectionKind;
  }
  if (hasStartingPointSnapshot && snapshotKind !== undefined) {
    summary.snapshotKind = snapshotKind;
  }
  if (startingPointId !== undefined) {
    summary.startingPointId = startingPointId;
  }
  if (selectedArtifactIdentity !== undefined) {
    summary.selectedArtifactIdentity = selectedArtifactIdentity;
  }
  if (fallbackReason !== undefined) {
    summary.fallbackReason = fallbackReason;
  }
  return summary;
}

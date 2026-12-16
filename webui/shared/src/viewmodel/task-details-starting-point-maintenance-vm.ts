/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  BranchMaintenanceOutcome,
  BranchMaintenanceStatus,
  BranchMaintenanceStatusResponse,
  Layer4ArtifactSummary,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

type OptionalString = string | null | undefined;

export interface TaskDetailsStartingPointMaintenanceSessionInput {
  vcs?: {
    repo_url?: OptionalString;
    branch?: OptionalString;
  } | null;
}

export interface TaskDetailsStartingPointMaintenanceInput {
  session?: TaskDetailsStartingPointMaintenanceSessionInput | null | undefined;
  status?: BranchMaintenanceStatusResponse | null | undefined;
}

export interface TaskDetailsStartingPointMaintenanceVM {
  kind: 'starting-point-maintenance-status';
  title: string;
  repoUrl: string;
  refName: string;
  isInFlight: boolean;
  outcome?: BranchMaintenanceOutcome;
  stateLabel: string;
  resolvedSourceCommit?: string;
  selectedArtifactIdentity?: string;
  previousArtifactIdentity?: string;
  message?: string;
  startedAt?: string;
  completedAt?: string;
  consecutiveFailures?: number;
  nextRetryAt?: string;
}

function trimString(value: OptionalString): string | undefined {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

function refCandidates(refName: string): Set<string> {
  if (refName.startsWith('refs/')) {
    return new Set([refName]);
  }
  return new Set([refName, `refs/heads/${refName}`]);
}

function refsMatch(sessionRef: string, statusRef: string): boolean {
  if (sessionRef === statusRef) return true;
  const sessionCandidates = refCandidates(sessionRef);
  const statusCandidates = refCandidates(statusRef);
  for (const candidate of sessionCandidates) {
    if (statusCandidates.has(candidate)) return true;
  }
  return false;
}

function artifactIdentity(artifact: Layer4ArtifactSummary | null | undefined): string | undefined {
  return trimString(artifact?.artifact_identity);
}

function artifactCommit(artifact: Layer4ArtifactSummary | null | undefined): string | undefined {
  return trimString(artifact?.resolved_source_commit);
}

function statusHasVisibleData(status: BranchMaintenanceStatus): boolean {
  return Boolean(
    status.in_flight ||
      status.last_result ||
      status.previous_valid_artifact ||
      status.next_retry_at ||
      status.consecutive_failures > 0,
  );
}

function statusWeight(status: BranchMaintenanceStatus): number {
  if (status.in_flight) return 4;
  if (status.last_result?.artifact) return 3;
  if (status.last_result) return 2;
  if (status.previous_valid_artifact || status.next_retry_at) return 1;
  return 0;
}

function outcomeLabel(outcome: BranchMaintenanceOutcome | undefined): string {
  switch (outcome) {
    case 'built':
      return format(t({ ctx: 'starting point build state' })`built`);
    case 'already-current':
      return format(t({ ctx: 'starting point build state' })`current`);
    case 'failed':
      return format(t({ ctx: 'starting point build state' })`failed`);
    case 'backing-off':
      return format(t({ ctx: 'starting point build state' })`backing off`);
    default:
      return format(t({ ctx: 'starting point build state' })`status`);
  }
}

/**
 * Derives the compact Task Details branch-maintenance badge for the focused
 * session. It only returns a VM when the REST status has data for the same
 * repository and branch/ref; unrelated tracked refs stay quiet.
 */
export function buildTaskDetailsStartingPointMaintenanceStatus(
  input: TaskDetailsStartingPointMaintenanceInput | null | undefined,
): TaskDetailsStartingPointMaintenanceVM | null {
  const sessionRepo = trimString(input?.session?.vcs?.repo_url);
  const sessionRef = trimString(input?.session?.vcs?.branch);
  const statuses = input?.status?.statuses ?? [];
  if (!sessionRepo || !sessionRef || statuses.length === 0) return null;

  const matches = statuses
    .filter(status => {
      const keyRepo = trimString(status.key?.repo_url);
      const keyRef = trimString(status.key?.ref_name);
      return (
        keyRepo === sessionRepo &&
        keyRef !== undefined &&
        refsMatch(sessionRef, keyRef) &&
        statusHasVisibleData(status)
      );
    })
    .sort((a, b) => statusWeight(b) - statusWeight(a));

  const status = matches[0];
  if (!status) return null;

  const lastResult = status.last_result ?? undefined;
  const selectedArtifact = lastResult?.artifact ?? undefined;
  const previousArtifact =
    lastResult?.previous_valid_artifact ?? status.previous_valid_artifact ?? undefined;
  const resolvedSourceCommit =
    trimString(lastResult?.resolved_source_commit) ??
    artifactCommit(selectedArtifact) ??
    artifactCommit(previousArtifact);
  const selectedArtifactIdentity = artifactIdentity(selectedArtifact);
  const previousArtifactIdentity = artifactIdentity(previousArtifact);
  const outcome = lastResult?.outcome;
  const isInFlight = Boolean(status.in_flight);

  const vm: TaskDetailsStartingPointMaintenanceVM = {
    kind: 'starting-point-maintenance-status',
    title: format(t`Starting point build`),
    repoUrl: sessionRepo,
    refName: trimString(status.key.ref_name) ?? sessionRef,
    isInFlight,
    stateLabel: isInFlight
      ? format(t({ ctx: 'starting point build state' })`building`)
      : outcomeLabel(outcome),
  };
  if (outcome !== undefined) {
    vm.outcome = outcome;
  }
  if (resolvedSourceCommit !== undefined) {
    vm.resolvedSourceCommit = resolvedSourceCommit;
  }
  if (selectedArtifactIdentity !== undefined) {
    vm.selectedArtifactIdentity = selectedArtifactIdentity;
  }
  if (previousArtifactIdentity !== undefined) {
    vm.previousArtifactIdentity = previousArtifactIdentity;
  }
  const message = trimString(lastResult?.message);
  if (message !== undefined) {
    vm.message = message;
  }
  const startedAt = trimString(status.in_flight?.started_at);
  if (startedAt !== undefined) {
    vm.startedAt = startedAt;
  }
  const completedAt = trimString(lastResult?.completed_at);
  if (completedAt !== undefined) {
    vm.completedAt = completedAt;
  }
  if (status.consecutive_failures > 0) {
    vm.consecutiveFailures = status.consecutive_failures;
  }
  const nextRetryAt = trimString(status.next_retry_at);
  if (nextRetryAt !== undefined) {
    vm.nextRetryAt = nextRetryAt;
  }

  return vm;
}

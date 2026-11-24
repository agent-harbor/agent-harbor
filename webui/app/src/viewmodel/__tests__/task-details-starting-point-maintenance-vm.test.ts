/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { describe, expect, it } from 'vitest';

import type { BranchMaintenanceStatusResponse, Session } from '../../lib/api';
import { buildTaskDetailsStartingPointMaintenanceStatus } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-maintenance-vm';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function session(branch = 'main'): Pick<Session, 'vcs'> {
  return {
    vcs: {
      repo_url: 'https://github.com/agent-harbor/core.git',
      branch,
    },
  };
}

function statusResponse(overrides?: {
  refName?: string;
  repoUrl?: string;
  inFlight?: boolean;
  outcome?: 'built' | 'already-current' | 'failed' | 'backing-off';
  artifactIdentity?: string | null;
  previousArtifactIdentity?: string | null;
  consecutiveFailures?: number;
  nextRetryAt?: string | null;
}): BranchMaintenanceStatusResponse {
  const refName = overrides?.refName ?? 'refs/heads/main';
  const repoUrl = overrides?.repoUrl ?? 'https://github.com/agent-harbor/core.git';
  const outcome = overrides?.outcome ?? 'built';
  const artifactIdentity =
    overrides?.artifactIdentity === undefined ? 'artifact:current' : overrides.artifactIdentity;
  const previousArtifactIdentity =
    overrides?.previousArtifactIdentity === undefined
      ? 'artifact:previous'
      : overrides.previousArtifactIdentity;
  return {
    configuredTrackedRefs: [],
    statuses: [
      {
        key: {
          project: 'agent-harbor',
          repo_url: repoUrl,
          ref_name: refName,
          environment: { kind: 'devcontainer', name: 'default' },
          architecture: { os: 'linux', arch: 'x86_64', variant: null },
          artifact_kind: 'oci-image',
        },
        in_flight: overrides?.inFlight
          ? {
              trigger: 'manual',
              started_at: '2026-07-05T10:00:00Z',
            }
          : null,
        last_result: {
          outcome,
          trigger: 'manual',
          resolved_source_commit: 'commit-1',
          artifact: artifactIdentity
            ? {
                artifact_identity: artifactIdentity,
                resolved_source_commit: 'commit-1',
                source_ref: refName,
                created_at: '2026-07-05T10:01:00Z',
              }
            : null,
          previous_valid_artifact: previousArtifactIdentity
            ? {
                artifact_identity: previousArtifactIdentity,
                resolved_source_commit: 'commit-0',
                source_ref: refName,
                created_at: '2026-07-04T10:01:00Z',
              }
            : null,
          message:
            outcome === 'backing-off'
              ? 'Layer-4 build failed; retry scheduled'
              : outcome === 'failed'
                ? 'Layer-4 build failed'
                : 'Layer-4 artifact built',
          completed_at: '2026-07-05T10:02:00Z',
        },
        previous_valid_artifact: previousArtifactIdentity
          ? {
              artifact_identity: previousArtifactIdentity,
              resolved_source_commit: 'commit-0',
              source_ref: refName,
              created_at: '2026-07-04T10:01:00Z',
            }
          : null,
        next_retry_at: overrides?.nextRetryAt ?? null,
        consecutive_failures: overrides?.consecutiveFailures ?? 0,
      },
    ],
    count: 1,
  };
}

describe('Task Details starting-point branch-maintenance VM', () => {
  it('matches a session branch main to a refs/heads/main maintenance key', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: statusResponse({ refName: 'refs/heads/main' }),
    });
    const logPath = writeTestLog('starting-point-maintenance-main-ref', JSON.stringify(vm));

    expect(vm?.refName, `log: ${logPath}`).toBe('refs/heads/main');
    expect(vm?.selectedArtifactIdentity, `log: ${logPath}`).toBe('artifact:current');
  });

  it('matches a session refs/heads/main branch to a bare main maintenance key', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('refs/heads/main'),
      status: statusResponse({ refName: 'main' }),
    });
    const logPath = writeTestLog('starting-point-maintenance-bare-main-ref', JSON.stringify(vm));

    expect(vm?.refName, `log: ${logPath}`).toBe('main');
    expect(vm?.selectedArtifactIdentity, `log: ${logPath}`).toBe('artifact:current');
  });

  it('preserves exact refs from the matching status key', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('refs/pull/42/head'),
      status: statusResponse({ refName: 'refs/pull/42/head' }),
    });
    const logPath = writeTestLog('starting-point-maintenance-exact-ref', JSON.stringify(vm));

    expect(vm?.refName, `log: ${logPath}`).toBe('refs/pull/42/head');
  });

  it('prefers in-flight matching status and exposes started time', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: statusResponse({ inFlight: true }),
    });
    const logPath = writeTestLog('starting-point-maintenance-in-flight', JSON.stringify(vm));

    expect(vm?.isInFlight, `log: ${logPath}`).toBe(true);
    expect(vm?.stateLabel, `log: ${logPath}`).toBe('building');
    expect(vm?.startedAt, `log: ${logPath}`).toBe('2026-07-05T10:00:00Z');
  });

  it('exposes completed artifact status metadata', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: statusResponse({ outcome: 'already-current', artifactIdentity: 'artifact:cached' }),
    });
    const logPath = writeTestLog('starting-point-maintenance-artifact', JSON.stringify(vm));

    expect(vm?.outcome, `log: ${logPath}`).toBe('already-current');
    expect(vm?.stateLabel, `log: ${logPath}`).toBe('current');
    expect(vm?.resolvedSourceCommit, `log: ${logPath}`).toBe('commit-1');
    expect(vm?.selectedArtifactIdentity, `log: ${logPath}`).toBe('artifact:cached');
    expect(vm?.completedAt, `log: ${logPath}`).toBe('2026-07-05T10:02:00Z');
  });

  it('exposes failed backoff with previous artifact and next retry', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: statusResponse({
        outcome: 'backing-off',
        artifactIdentity: null,
        previousArtifactIdentity: 'artifact:last-good',
        consecutiveFailures: 2,
        nextRetryAt: '2026-07-05T10:10:00Z',
      }),
    });
    const logPath = writeTestLog('starting-point-maintenance-backoff', JSON.stringify(vm));

    expect(vm?.outcome, `log: ${logPath}`).toBe('backing-off');
    expect(vm?.stateLabel, `log: ${logPath}`).toBe('backing off');
    expect(vm?.previousArtifactIdentity, `log: ${logPath}`).toBe('artifact:last-good');
    expect(vm?.consecutiveFailures, `log: ${logPath}`).toBe(2);
    expect(vm?.nextRetryAt, `log: ${logPath}`).toBe('2026-07-05T10:10:00Z');
  });

  it('returns null when no maintenance status matches the focused session', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: statusResponse({ repoUrl: 'https://github.com/agent-harbor/other.git' }),
    });
    const logPath = writeTestLog('starting-point-maintenance-no-match', String(vm));

    expect(vm, `log: ${logPath}`).toBeNull();
  });

  it('returns null when a matching maintenance status has no visible metadata', () => {
    const response = statusResponse();
    response.statuses[0] = {
      ...response.statuses[0]!,
      in_flight: null,
      last_result: null,
      previous_valid_artifact: null,
      next_retry_at: null,
      consecutive_failures: 0,
    };
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: response,
    });
    const logPath = writeTestLog('starting-point-maintenance-no-visible-status', String(vm));

    expect(vm, `log: ${logPath}`).toBeNull();
  });

  it('shows no badge for a server that tracks no refs (the unconfigured 200)', () => {
    const vm = buildTaskDetailsStartingPointMaintenanceStatus({
      session: session('main'),
      status: { configuredTrackedRefs: [], statuses: [], count: 0 },
    });
    const logPath = writeTestLog('starting-point-maintenance-unconfigured', String(vm));

    expect(vm, `log: ${logPath}`).toBeNull();
  });
});

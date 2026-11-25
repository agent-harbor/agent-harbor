/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { MockSessionInput, TestContext } from './mock-server';

export const taskId = 'task-rest-m66-starting-points';
export const managerSessionId = 'm66-manager-session';
export const leafSessionId = 'm66-focused-review-session';
export const repoUrl = 'https://github.com/agent-harbor/core.git';
export const branch = 'dev';
export const refName = 'refs/heads/dev';
export const startingPointId = 'sp-agent-harbor-dev-layer4';
export const selectedArtifactIdentity = 'oci://registry.example/agent-harbor/dev:layer4-20260706';
export const contentId = 'sha256:m66-selected-layer4';
export const fallbackReason = 'clean request reused the nearest compatible Layer-4 artifact';
export const resolvedCommit = 'm66-build-commit';

export const leafSession: MockSessionInput = {
  id: leafSessionId,
  status: 'running',
  prompt: 'Review Agent Harbor starting-point observability',
  startedAt: '2026-07-06T08:01:00Z',
  parentSessionIds: [managerSessionId],
  vcs: {
    repo_url: repoUrl,
    branch,
  },
  runtime: { type: 'local' },
  workspace: {
    snapshotProvider: 'starting-point-image',
    mountPath: '/workspaces/agent-harbor',
  },
  agent: { type: 'codex', version: 'latest' },
  baseSnapshot: {
    kind: 'starting-point-image',
    id: startingPointId,
    contentId,
  },
  startingPointSelection: {
    kind: 'image-backed',
    startingPointId,
    selectedArtifactIdentity,
    fallbackReason,
  },
  startingPointFallbackReason: fallbackReason,
  links: {
    self: `/api/v1/sessions/${leafSessionId}`,
    events: `/api/v1/sessions/${leafSessionId}/events`,
    logs: `/api/v1/sessions/${leafSessionId}/logs`,
  },
  recent_events: [
    {
      type: 'thinking',
      sessionId: leafSessionId,
      thought: 'Inspecting image-backed starting-point status surfaces.',
      ts: '2026-07-06T08:02:00Z',
    },
  ],
};

export const sessions: MockSessionInput[] = [
  {
    id: managerSessionId,
    status: 'completed',
    prompt: 'Coordinate M66 validation',
    startedAt: '2026-07-06T08:00:00Z',
    vcs: {
      repo_url: repoUrl,
      branch,
    },
  },
  leafSession,
];

export const taskSessionsResponse = {
  task_id: taskId,
  total: 2,
  sessions: [
    {
      id: managerSessionId,
      role: 'coordinator',
      status: 'completed',
      prompt: 'Coordinate M66 validation',
      started_at: '2026-07-06T08:00:00Z',
    },
    {
      id: leafSessionId,
      role: 'reviewer',
      status: 'running',
      prompt: leafSession.prompt,
      started_at: leafSession.startedAt,
      parentSessionIds: [managerSessionId],
      baseSnapshot: leafSession.baseSnapshot,
      startingPointSelection: leafSession.startingPointSelection,
      startingPointFallbackReason: fallbackReason,
    },
  ],
};

/** `GET /api/v1/sessions/{id}/changes` (`BranchChanges`) for a session with no recorded changes. */
export const sessionChangesResponse = {
  repo: '',
  branch: '',
  sessionId: leafSessionId,
  stage: 'working',
  record: {
    areq_changes: [],
    wide_blast_radius: [],
    spec_files: [],
    test_files: [],
    implementation_files: [],
    other_files: [],
  },
  byMilestone: [],
  byCommit: [],
};

export const sessionDetailsResponse = {
  id: leafSession.id,
  status: leafSession.status,
  task: {
    prompt: leafSession.prompt,
    attachments: {},
    labels: {},
  },
  agent: {
    agent: { software: 'Codex', version: 'latest' },
    model: 'default',
    count: 1,
    settings: {},
  },
  runtime: leafSession.runtime,
  workspace: leafSession.workspace,
  vcs: leafSession.vcs,
  baseSnapshot: leafSession.baseSnapshot,
  startingPointSelection: leafSession.startingPointSelection,
  startingPointFallbackReason: fallbackReason,
  links: leafSession.links,
  recent_events: leafSession.recent_events,
  started_at: leafSession.startedAt,
};

export const timelineResponse = {
  sessionId: leafSessionId,
  durationSec: 60,
  currentTime: 60,
  moments: [],
  fsSnapshots: [],
};

export const diffResponse = {
  subject: { kind: 'session', id: leafSessionId },
  from: { kind: 'starting-point-image', id: startingPointId, contentId },
  to: { kind: 'snapshot', id: 'm66-head-snapshot', contentId: 'sha256:m66-head' },
  diff: '',
  stat: '',
  filesChanged: 0,
  linesAdded: 0,
  linesRemoved: 0,
  files: [],
};

export const filesResponse = {
  items: [],
  total: 0,
  page: 1,
  perPage: 100,
  baseSnapshot: { kind: 'starting-point-image', id: startingPointId, contentId },
  snapshot: { kind: 'snapshot', id: 'm66-head-snapshot', contentId: 'sha256:m66-head' },
};

export const branchesResponse = { branches: [] };
export const feedbackResponse = { taskId, total: 0, items: [] };
export const milestonesResponse = { taskId, files: [], pendingFeedback: [] };
export const semanticSearchStatusResponse = { exists: false, dbPath: '' };

export const branchMaintenanceStatusResponse = {
  configuredTrackedRefs: [
    {
      project: 'agent-harbor',
      'repo-url': repoUrl,
      ref: refName,
      'execution-environments': [
        {
          kind: 'devcontainer',
          name: 'agent-harbor',
          os: 'linux',
          arch: 'x86_64',
          'artifact-kind': 'oci-image',
        },
      ],
      'refresh-cadence': '15m',
      'stale-after': '1h',
    },
  ],
  statuses: [
    {
      key: {
        project: 'agent-harbor',
        repo_url: repoUrl,
        ref_name: refName,
        environment: { kind: 'devcontainer', name: 'agent-harbor' },
        architecture: { os: 'linux', arch: 'x86_64', variant: null },
        artifact_kind: 'oci-image',
      },
      in_flight: null,
      last_result: {
        outcome: 'built',
        trigger: 'manual',
        resolved_source_commit: resolvedCommit,
        artifact: {
          artifact_identity: selectedArtifactIdentity,
          resolved_source_commit: resolvedCommit,
          source_ref: refName,
          created_at: '2026-07-06T08:00:30Z',
        },
        previous_valid_artifact: null,
        message: 'Layer-4 artifact ready for dev',
        completed_at: '2026-07-06T08:00:45Z',
      },
      previous_valid_artifact: null,
      next_retry_at: null,
      consecutive_failures: 0,
    },
  ],
  count: 1,
};

export const imageGcStatusResponse = {
  activeImageArtifactCount: 2,
  activeProviderNativeReferenceCount: 2,
  missingProviderNativeReferenceCount: 0,
  groups: [
    {
      artifactKind: 'oci-image',
      provider: 'oci',
      count: 2,
      providerNativeReferenceCount: 2,
      missingProviderNativeReferenceCount: 0,
      totalSizeBytes: 4096,
      totalActualSizeBytes: 2048,
      totalLogicalSizeBytes: 8192,
      totalCloudStorageCostMicros: 0,
      artifacts: [
        {
          startingPointId,
          repoUrl,
          recordKind: 'clean-build',
          artifactKind: 'oci-image',
          artifactIdentity: selectedArtifactIdentity,
          parentArtifactIdentity: 'oci://registry.example/agent-harbor/dev:layer3',
          provider: 'oci',
          providerReference: selectedArtifactIdentity,
          providerMetadata: { layer: '4' },
          resolvedSourceCommit: resolvedCommit,
          sourceRef: refName,
          recipeCacheKey: 'm66-layer4-dev',
          retentionClass: 'cache',
          sizeBytes: 4096,
          actualSizeBytes: 2048,
          logicalSizeBytes: 8192,
          cloudStorageCostMicros: null,
          artifactCreatedAt: '2026-07-06T08:00:30Z',
          artifactLastUsedAt: '2026-07-06T08:01:00Z',
          artifactUseCount: 1,
        },
      ],
    },
  ],
  intentTracking: {
    status: 'available',
    unfinishedCount: 1,
    malformedCount: 0,
    unfinishedByProvider: [
      {
        provider: 'aws-ec2',
        count: 1,
        statuses: [{ status: 'remote-create-in-flight', count: 1 }],
      },
    ],
    message: null,
  },
  lastReconciliation: {
    status: 'succeeded',
    message: 'startup image reconciliation completed successfully',
    runId: 'm66-reconcile-run',
    source: 'daemon-startup',
    startedAt: '2026-07-06T07:59:00Z',
    finishedAt: '2026-07-06T07:59:02Z',
    dryRun: false,
    adoptedInFlightBuilds: 0,
    deletedOrphanedCloudImages: 0,
    staleLocksRemoved: 0,
    partialFinalizationsRemoved: 0,
    staleCreateIntentsRemoved: 0,
    reclaimedCloudStorageCostMicros: 0,
  },
};

export const expectedStartingPointObservability = {
  selectedStartingPointId: startingPointId,
  selectedArtifactIdentity,
  fallbackReason,
  branchMaintenanceState: 'built',
  branchMaintenanceCommit: resolvedCommit,
  branchMaintenanceSelectedArtifact: selectedArtifactIdentity,
  branchMaintenanceMessage: 'Layer-4 artifact ready for dev',
  imageGcState: 'pending intents',
  imageGcCount: '2 images',
  imageGcIntents: '1 intent',
  imageGcGroup: 'oci-image/oci: 2',
  imageGcMessage: '1 unfinished cloud image intent',
  reconciliationTitle: /last reconciliation succeeded/,
};

export async function seedM66StartingPointMockResponses(context: TestContext): Promise<void> {
  await context.setSessionsState(sessions);

  const jsonHeaders = { 'Content-Type': 'application/json' };

  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/tasks/${taskId}/sessions`,
    response: { status: 200, headers: jsonHeaders, body: taskSessionsResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/events`,
    response: { status: 200, headers: { 'Content-Type': 'text/event-stream' }, body: '' },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/timeline`,
    response: { status: 200, headers: jsonHeaders, body: timelineResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/diff`,
    response: { status: 200, headers: jsonHeaders, body: diffResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/files`,
    response: { status: 200, headers: jsonHeaders, body: filesResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/fs-snapshots`,
    response: { status: 200, headers: jsonHeaders, body: { snapshots: [] } },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/sudo-approvals`,
    response: { status: 200, headers: jsonHeaders, body: { items: [] } },
  });
  // The task page's changes sidebar reads the focused session's changes
  // (`GET /api/v1/sessions/{id}/changes`). The mock server matches an
  // expectation by substring, first registered first, so without this entry the
  // session-details expectation below answered that read with the session
  // object, which has no `byCommit`, and the page failed to render. The session
  // has no recorded changes: an empty record, ungrouped.
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}/changes`,
    response: { status: 200, headers: jsonHeaders, body: sessionChangesResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/sessions/${leafSessionId}`,
    response: { status: 200, headers: jsonHeaders, body: sessionDetailsResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: '/api/v1/branches',
    response: { status: 200, headers: jsonHeaders, body: branchesResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/tasks/${taskId}/feedback`,
    response: { status: 200, headers: jsonHeaders, body: feedbackResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: `/api/v1/tasks/${taskId}/milestones`,
    response: { status: 200, headers: jsonHeaders, body: milestonesResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: '/api/v1/semantic-search/status',
    response: { status: 200, headers: jsonHeaders, body: semanticSearchStatusResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: '/api/v1/starting-points/branch-maintenance/status',
    response: { status: 200, headers: jsonHeaders, body: branchMaintenanceStatusResponse },
  });
  await context.expectRequest({
    method: 'GET',
    urlPattern: '/api/v1/starting-points/gc/status',
    response: { status: 200, headers: jsonHeaders, body: imageGcStatusResponse },
  });
}

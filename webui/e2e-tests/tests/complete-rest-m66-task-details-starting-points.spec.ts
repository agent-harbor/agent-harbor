/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

test.describe('Complete REST M66 Task Details starting-point observability', () => {
  test('e2e_complete_rest_m66_task_details_renders_starting_point_observability', async ({
    page,
  }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m66-task-details-starting-points');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');

    const taskId = 'task-rest-m66-starting-points';
    const managerSessionId = 'm66-manager-session';
    const leafSessionId = 'm66-focused-review-session';
    const repoUrl = 'https://github.com/agent-harbor/core.git';
    const branch = 'dev';
    const refName = 'refs/heads/dev';
    const startingPointId = 'sp-agent-harbor-dev-layer4';
    const selectedArtifactIdentity = 'oci://registry.example/agent-harbor/dev:layer4-20260706';
    const contentId = 'sha256:m66-selected-layer4';
    const fallbackReason = 'clean request reused the nearest compatible Layer-4 artifact';
    const resolvedCommit = 'm66-build-commit';

    const leafSession = {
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
    const sessions = [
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
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    let branchMaintenanceStatusRequests = 0;
    let imageGcStatusRequests = 0;

    await page.route(`**/api/v1/tasks/${taskId}/sessions`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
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
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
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
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/events`, async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/timeline`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          sessionId: leafSessionId,
          durationSec: 60,
          currentTime: 60,
          moments: [],
          fsSnapshots: [],
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/diff`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          subject: { kind: 'session', id: leafSessionId },
          from: { kind: 'starting-point-image', id: startingPointId, contentId },
          to: { kind: 'snapshot', id: 'm66-head-snapshot', contentId: 'sha256:m66-head' },
          diff: '',
          stat: '',
          filesChanged: 0,
          linesAdded: 0,
          linesRemoved: 0,
          files: [],
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/files**`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          items: [],
          total: 0,
          page: 1,
          perPage: 100,
          baseSnapshot: { kind: 'starting-point-image', id: startingPointId, contentId },
          snapshot: { kind: 'snapshot', id: 'm66-head-snapshot', contentId: 'sha256:m66-head' },
        }),
      });
    });

    await page.route('**/api/v1/branches?**', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ branches: [] }),
      });
    });

    await page.route(`**/api/v1/tasks/${taskId}/feedback?**`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ taskId, total: 0, items: [] }),
      });
    });

    await page.route(`**/api/v1/tasks/${taskId}/milestones`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ taskId, files: [], pendingFeedback: [] }),
      });
    });

    await page.route('**/api/v1/semantic-search/status?**', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ exists: false, dbPath: '' }),
      });
    });

    await page.route('**/api/v1/starting-points/branch-maintenance/status', async route => {
      branchMaintenanceStatusRequests += 1;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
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
        }),
      });
    });

    await page.route('**/api/v1/starting-points/gc/status', async route => {
      imageGcStatusRequests += 1;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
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
        }),
      });
    });

    try {
      const branchMaintenanceRequest = page.waitForRequest(request =>
        request.url().includes('/api/v1/starting-points/branch-maintenance/status'),
      );
      const imageGcRequest = page.waitForRequest(request =>
        request.url().includes('/api/v1/starting-points/gc/status'),
      );

      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
      await branchMaintenanceRequest;
      await imageGcRequest;

      await expect(page.getByTestId('task-details-starting-point-summary')).toBeVisible({
        timeout: 10_000,
      });
      await expect(page.getByTestId('task-details-selected-starting-point-id')).toHaveText(
        startingPointId,
      );
      await expect(page.getByTestId('task-details-selected-artifact-identity')).toHaveText(
        selectedArtifactIdentity,
      );
      await expect(page.getByTestId('task-details-starting-point-fallback-reason')).toHaveText(
        fallbackReason,
      );

      await expect(
        page.getByTestId('task-details-starting-point-maintenance-status'),
      ).toBeVisible();
      await expect(page.getByTestId('task-details-starting-point-maintenance-state')).toHaveText(
        'built',
      );
      await expect(page.getByTestId('task-details-starting-point-maintenance-commit')).toHaveText(
        resolvedCommit,
      );
      await expect(
        page.getByTestId('task-details-starting-point-maintenance-selected-artifact'),
      ).toHaveText(selectedArtifactIdentity);
      await expect(page.getByTestId('task-details-starting-point-maintenance-message')).toHaveText(
        'Layer-4 artifact ready for dev',
      );

      await expect(page.getByTestId('task-details-starting-point-image-gc-status')).toBeVisible();
      await expect(page.getByTestId('task-details-starting-point-image-gc-state')).toHaveText(
        'pending intents',
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-count')).toHaveText(
        '2 images',
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-intents')).toHaveText(
        '1 intent',
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-group')).toHaveText(
        'oci-image/oci: 2',
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-message')).toHaveText(
        '1 unfinished cloud image intent',
      );
      await expect(page.getByTestId('task-details-starting-point-image-gc-status')).toHaveAttribute(
        'title',
        /last reconciliation succeeded/,
      );

      expect(branchMaintenanceStatusRequests).toBeGreaterThan(0);
      expect(imageGcStatusRequests).toBeGreaterThan(0);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});

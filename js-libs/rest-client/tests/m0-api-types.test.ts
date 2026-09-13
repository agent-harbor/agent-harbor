/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Tests for M0 REST API types and client methods.
 *
 * These tests verify:
 * - New type exports are correct (import and use them)
 * - API method signatures exist on the client class
 * - Types match the Rust server's JSON contract
 */

import { describe, it, expect } from 'vitest';
import type {
  ExecutorSummaryResponse,
  OsExecutorCount,
  FleetAvailabilityResponse,
  OsAvailability as _OsAvailability,
  FleetAvailabilityQuery,
  MilestoneProgressResponse,
  MilestoneFileProgress as _MilestoneFileProgress,
  MilestoneDetail as _MilestoneDetail,
  DeliverableCounts,
  VerificationCounts,
  MilestoneSummary as _MilestoneSummary,
  PendingFeedbackItem as _PendingFeedbackItem,
  FeedbackListResponse,
  FeedbackResponseItem as _FeedbackResponseItem,
  FeedbackStatus,
  FeedbackLinks,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  SemanticSearchStatusResponse,
  SemanticSearchRequest,
  SemanticSearchResponse,
  RankedResult as _RankedResult,
  DocumentMeta as _DocumentMeta,
  MatchType,
  TaskDiffResponse,
  CreateSnapshotRequest,
  ListSnapshotsResponse,
  SnapshotDiffResponse,
  SessionDiffResponse,
  SnapshotMetadata,
  CreateTaskRequest,
  WorkspaceConfig,
  FleetConfig,
} from '../src/types.js';
import { ApiClient } from '../src/client.js';

// =============================================================================
// Type Export Verification Tests
// =============================================================================

describe('test_executor_summary_types', () => {
  it('ExecutorSummaryResponse has correct structure', () => {
    const response: ExecutorSummaryResponse = {
      total: 5,
      available: 3,
      byOs: {
        linux: { total: 3, available: 2 },
        macos: { total: 1, available: 1 },
        windows: { total: 1, available: 0 },
      },
    };

    expect(response.total).toBe(5);
    expect(response.available).toBe(3);
    expect(response.byOs.linux.total).toBe(3);
    expect(response.byOs.linux.available).toBe(2);
    expect(response.byOs.windows.available).toBe(0);
  });

  it('OsExecutorCount has total and available fields', () => {
    const count: OsExecutorCount = { total: 2, available: 1 };
    expect(count.total).toBe(2);
    expect(count.available).toBe(1);
  });

  it('FleetAvailabilityResponse has correct structure', () => {
    const response: FleetAvailabilityResponse = {
      totalHosts: 4,
      availableHosts: 3,
      byOs: [
        { os: 'linux', total: 2, available: 2, hosts: ['linux-01', 'linux-02'] },
        { os: 'macos', total: 1, available: 1, hosts: ['macos-01'] },
      ],
    };

    expect(response.totalHosts).toBe(4);
    expect(response.availableHosts).toBe(3);
    expect(response.byOs).toHaveLength(2);
    expect(response.byOs[0]?.hosts).toContain('linux-01');
  });

  it('FleetAvailabilityQuery is optional fields', () => {
    const query: FleetAvailabilityQuery = {};
    expect(query.os).toBeUndefined();

    const filtered: FleetAvailabilityQuery = { os: 'linux', status: 'available' };
    expect(filtered.os).toBe('linux');
  });

  it('getExecutorSummary method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.getExecutorSummary).toBe('function');
  });

  it('getFleetAvailability method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.getFleetAvailability).toBe('function');
  });
});

describe('test_complete_rest_m3_task_request_types', () => {
  it('CreateTaskRequest supports fleet.requiredHosts for host pinning', () => {
    const fleet: FleetConfig = {
      mode: 'single',
      requiredHosts: ['linux-01'],
    };
    const workspace: WorkspaceConfig = {
      snapshotPreference: ['zfs', 'btrfs'],
    };
    const request: CreateTaskRequest = {
      prompt: 'Pin this task to a single executor',
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      workspace,
      agents: [{ type: 'claude-code', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
      fleet,
    };

    expect(request.fleet?.requiredHosts).toEqual(['linux-01']);
    expect(request.workspace?.snapshotPreference).toEqual(['zfs', 'btrfs']);
    expect('executionHostId' in request.workspace!).toBe(false);
  });
});

describe('test_milestone_progress_types', () => {
  it('MilestoneProgressResponse has correct structure', () => {
    const response: MilestoneProgressResponse = {
      taskId: 'task-123',
      files: [
        {
          path: 'specs/Public/Feature.milestones.org',
          title: 'Feature Milestones',
          currentMilestone: 'M1',
          status: 'in_progress',
          lastUpdated: '2026-04-16',
          milestones: [
            {
              id: 'M0',
              title: 'Setup',
              status: 'completed',
              deliverables: { done: 3, total: 3 },
              verifications: { passing: 2, failing: 0, pending: 0 },
            },
            {
              id: 'M1',
              title: 'Implementation',
              status: 'in_progress',
              deliverables: { done: 1, total: 4 },
              verifications: { passing: 0, failing: 1, pending: 2 },
            },
          ],
          summary: {
            totalMilestones: 2,
            completedMilestones: 1,
            progressPercent: 50,
            currentMilestoneTitle: 'Implementation',
          },
        },
      ],
      pendingFeedback: [
        {
          feedbackId: 'fb-1',
          feedbackType: 'question',
          question: 'Should I proceed?',
          createdAt: '2026-04-16T10:00:00Z',
          status: 'pending',
        },
      ],
    };

    expect(response.taskId).toBe('task-123');
    expect(response.files).toHaveLength(1);
    expect(response.files[0]?.milestones).toHaveLength(2);
    expect(response.files[0]?.summary.progressPercent).toBe(50);
    expect(response.pendingFeedback).toHaveLength(1);
  });

  it('DeliverableCounts has done and total', () => {
    const counts: DeliverableCounts = { done: 5, total: 10 };
    expect(counts.done).toBe(5);
    expect(counts.total).toBe(10);
  });

  it('VerificationCounts has passing, failing, pending', () => {
    const counts: VerificationCounts = { passing: 3, failing: 1, pending: 2 };
    expect(counts.passing).toBe(3);
    expect(counts.failing).toBe(1);
    expect(counts.pending).toBe(2);
  });

  it('getTaskMilestones method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.getTaskMilestones).toBe('function');
  });
});

describe('test_feedback_api_methods', () => {
  it('FeedbackListResponse has correct structure', () => {
    const response: FeedbackListResponse = {
      taskId: 'task-123',
      items: [
        {
          id: '1',
          taskId: 'task-123',
          type: 'question',
          question: 'What approach?',
          status: 'pending',
          createdAt: '2026-04-16T10:00:00Z',
          updatedAt: '2026-04-16T10:00:00Z',
          links: {
            self: '/api/v1/tasks/task-123/feedback/1',
            respond: '/api/v1/tasks/task-123/feedback/1/respond',
          },
        },
      ],
      total: 1,
    };

    expect(response.taskId).toBe('task-123');
    expect(response.items).toHaveLength(1);
    expect(response.items[0]?.status).toBe('pending');
    expect(response.total).toBe(1);
  });

  it('FeedbackStatus covers all values', () => {
    const statuses: FeedbackStatus[] = ['pending', 'answered', 'expired', 'withdrawn'];
    expect(statuses).toHaveLength(4);
  });

  it('FeedbackLinks has correct structure', () => {
    const links: FeedbackLinks = {
      self: '/api/v1/tasks/t1/feedback/1',
      respond: '/api/v1/tasks/t1/feedback/1/respond',
      content: '/api/v1/tasks/t1/feedback/1/content',
    };

    expect(links.self).toBeDefined();
    expect(links.respond).toBeDefined();
    expect(links.content).toBeDefined();
  });

  it('RespondToFeedbackRequest and Response have correct structure', () => {
    const request: RespondToFeedbackRequest = { response: 'yes' };
    expect(request.response).toBe('yes');

    const response: RespondToFeedbackResponse = {
      id: '1',
      taskId: 'task-123',
      status: 'answered',
      message: 'Feedback response recorded successfully',
    };
    expect(response.status).toBe('answered');
  });

  it('listFeedback method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.listFeedback).toBe('function');
  });

  it('respondToFeedback method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.respondToFeedback).toBe('function');
  });
});

describe('test_semantic_search_types', () => {
  it('SemanticSearchStatusResponse has correct structure', () => {
    const response: SemanticSearchStatusResponse = {
      exists: true,
      documentCount: 42,
      dbPath: '/workspace/.ah/semantic-index.db',
    };

    expect(response.exists).toBe(true);
    expect(response.documentCount).toBe(42);
    expect(response.dbPath).toContain('semantic-index.db');
  });

  it('SemanticSearchRequest has correct structure', () => {
    const request: SemanticSearchRequest = {
      workspacePath: '/workspace',
      query: 'authentication flow',
      docTypes: ['spec', 'milestone'],
      limit: 10,
    };

    expect(request.workspacePath).toBe('/workspace');
    expect(request.query).toBe('authentication flow');
    expect(request.docTypes).toHaveLength(2);
  });

  it('SemanticSearchResponse has correct structure', () => {
    const response: SemanticSearchResponse = {
      results: [
        {
          document: {
            id: 'specs/auth.md',
            sourcePath: 'specs/auth.md',
            docType: 'spec',
            title: 'Authentication Spec',
            lastModified: '2026-04-15T12:00:00Z',
            tags: ['auth', 'security'],
          },
          score: 0.95,
          snippet: 'The authentication flow uses OAuth2...',
          matchType: 'hybrid',
        },
      ],
      query: 'authentication flow',
      documentCount: 42,
    };

    expect(response.results).toHaveLength(1);
    expect(response.results[0]?.score).toBe(0.95);
    expect(response.results[0]?.matchType).toBe('hybrid');
    expect(response.results[0]?.document.docType).toBe('spec');
    expect(response.documentCount).toBe(42);
  });

  it('MatchType covers all values', () => {
    const types: MatchType[] = ['keyword', 'semantic', 'hybrid'];
    expect(types).toHaveLength(3);
  });

  it('getSemanticSearchStatus method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.getSemanticSearchStatus).toBe('function');
  });

  it('semanticSearch method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.semanticSearch).toBe('function');
  });
});

describe('test_task_diff_types', () => {
  it('TaskDiffResponse has correct structure', () => {
    const response: TaskDiffResponse = {
      taskId: 'task-123',
      workspacePath: '/workspace',
      diff: 'diff --git a/file.ts b/file.ts\n...',
      stat: ' file.ts | 5 +++--\n 1 file changed, 3 insertions(+), 2 deletions(-)',
      filesChanged: 1,
      linesAdded: 3,
      linesRemoved: 2,
      untrackedFiles: ['new-file.ts'],
    };

    expect(response.taskId).toBe('task-123');
    expect(response.filesChanged).toBe(1);
    expect(response.linesAdded).toBe(3);
    expect(response.linesRemoved).toBe(2);
    expect(response.untrackedFiles).toContain('new-file.ts');
  });

  it('getTaskDiff method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.getTaskDiff).toBe('function');
  });
});

describe('test_agentharborfs_snapshot_types', () => {
  it('SnapshotMetadata has correct structure', () => {
    const snapshot: SnapshotMetadata = {
      id: '00000000000000000000000000000001',
      contentId: 'ah1s:b3:abc234:42',
      algorithm: 'b3',
      rootHash: 'abc234',
      sizeBytes: 42,
      workspacePath: '/workspace',
      sessionId: 'session-123',
      branchId: 'branch-main',
      name: 'midpoint',
      createdAt: '2026-05-13T00:00:00Z',
    };

    expect(snapshot.contentId).toMatch(/^ah1s:b3:/);
    expect(snapshot.rootHash).toBe('abc234');
    expect(snapshot.sizeBytes).toBe(42);
  });

  it('snapshot methods exist on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.listSnapshots).toBe('function');
    expect(typeof client.createSnapshot).toBe('function');
    expect(typeof client.getSnapshot).toBe('function');
    expect(typeof client.deleteSnapshot).toBe('function');
    expect(typeof client.diffSnapshots).toBe('function');
  });

  it('CreateSnapshotRequest supports workspace and session inputs', () => {
    const request: CreateSnapshotRequest = {
      workspacePath: '/workspace',
      sessionId: 'session-123',
      name: 'final',
    };

    expect(request.workspacePath).toBe('/workspace');
    expect(request.sessionId).toBe('session-123');
  });

  it('SnapshotDiffResponse carries snapshot references and stats', () => {
    const response: SnapshotDiffResponse = {
      from: {
        kind: 'snapshot',
        id: '00000000000000000000000000000001',
        contentId: 'ah1s:b3:abc234:42',
      },
      to: {
        kind: 'snapshot',
        id: '00000000000000000000000000000002',
        contentId: 'ah1s:b3:def567:50',
      },
      diff: 'diff --git a/file.txt b/file.txt\n',
      stat: 'file.txt | 1 +\n',
      filesChanged: 1,
      linesAdded: 1,
      linesRemoved: 0,
      files: [
        {
          path: 'file.txt',
          status: 'added',
          linesAdded: 1,
          linesRemoved: 0,
          binary: false,
        },
      ],
    };

    expect(response.from.kind).toBe('snapshot');
    expect(response.to.contentId).toMatch(/^ah1s:b3:/);
    expect(response.filesChanged).toBe(1);
    expect(response.files[0]?.binary).toBe(false);
  });

  it('SessionDiffResponse carries session subject and binary file markers', () => {
    const response: SessionDiffResponse = {
      subject: {
        kind: 'session',
        id: 'session-123',
      },
      from: {
        kind: 'snapshot',
        id: 'snap-base',
        contentId: 'ah1s:b3:base:1',
      },
      to: {
        kind: 'snapshot',
        id: 'snap-head',
        contentId: 'ah1s:b3:head:2',
      },
      diff: 'Binary files /dev/null and b/blob.bin differ\n',
      stat: 'blob.bin | Bin 0 -> 2 bytes\n',
      filesChanged: 1,
      linesAdded: 0,
      linesRemoved: 0,
      files: [
        {
          path: 'blob.bin',
          status: 'added',
          linesAdded: 0,
          linesRemoved: 0,
          binary: true,
        },
      ],
    };

    expect(response.subject.kind).toBe('session');
    expect(response.files[0]?.binary).toBe(true);
  });

  it('diffSession method exists on ApiClient', () => {
    const client = new ApiClient('http://localhost:8080/api/v1');
    expect(typeof client.diffSession).toBe('function');
  });

  it('ListSnapshotsResponse round-trips with camelCase keys', () => {
    const json =
      '{"snapshots":[{"id":"snap","contentId":"ah1s:b3:abc234:1","algorithm":"b3","rootHash":"abc234","sizeBytes":1,"workspacePath":"/w","createdAt":"2026-05-13T00:00:00Z"}]}';
    const parsed = JSON.parse(json) as ListSnapshotsResponse;
    expect(parsed.snapshots[0]?.contentId).toBe('ah1s:b3:abc234:1');
    expect(parsed.snapshots[0]?.workspacePath).toBe('/w');
  });
});

// =============================================================================
// JSON Round-Trip Tests (verify camelCase serialization)
// =============================================================================

describe('JSON round-trip compatibility', () => {
  it('ExecutorSummaryResponse round-trips with camelCase keys', () => {
    const json = '{"total":3,"available":2,"byOs":{"linux":{"total":2,"available":1}}}';
    const parsed = JSON.parse(json) as ExecutorSummaryResponse;
    expect(parsed.byOs.linux.total).toBe(2);
  });

  it('FleetAvailabilityResponse round-trips with camelCase keys', () => {
    const json =
      '{"totalHosts":4,"availableHosts":3,"byOs":[{"os":"linux","total":2,"available":2,"hosts":["h1"]}]}';
    const parsed = JSON.parse(json) as FleetAvailabilityResponse;
    expect(parsed.totalHosts).toBe(4);
    expect(parsed.byOs[0]?.hosts?.[0]).toBe('h1');
  });

  it('MilestoneProgressResponse round-trips with camelCase keys', () => {
    const json =
      '{"taskId":"t1","files":[{"path":"a.org","title":"T","currentMilestone":"M0","status":"planned","milestones":[],"summary":{"totalMilestones":0,"completedMilestones":0,"progressPercent":0}}],"pendingFeedback":[]}';
    const parsed = JSON.parse(json) as MilestoneProgressResponse;
    expect(parsed.taskId).toBe('t1');
    expect(parsed.files[0]?.currentMilestone).toBe('M0');
  });

  it('TaskDiffResponse round-trips with camelCase keys', () => {
    const json =
      '{"taskId":"t1","workspacePath":"/w","diff":"","stat":"","filesChanged":0,"linesAdded":0,"linesRemoved":0,"untrackedFiles":[]}';
    const parsed = JSON.parse(json) as TaskDiffResponse;
    expect(parsed.filesChanged).toBe(0);
    expect(parsed.untrackedFiles).toEqual([]);
  });
});

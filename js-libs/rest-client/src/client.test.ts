/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient } from './client.js';
import type {
  BranchMaintenanceStatusResponse,
  StartingPointImageGcStatusResponse,
} from './types.js';

class TestEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: TestEventSource[] = [];

  readonly url: string;
  readyState = TestEventSource.CONNECTING;
  onmessage: ((event: MessageEvent<string>) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  addEventListener = vi.fn();

  constructor(url: string) {
    this.url = url;
    TestEventSource.instances.push(this);
  }

  close() {
    this.readyState = TestEventSource.CLOSED;
  }
}

const originalEventSource = globalThis.EventSource;

describe('ApiClient', () => {
  afterEach(() => {
    TestEventSource.instances = [];
    if (originalEventSource) {
      globalThis.EventSource = originalEventSource;
    } else {
      Reflect.deleteProperty(globalThis, 'EventSource');
    }
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('serializes listSessions tenant and project filters with REST query names', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () =>
        JSON.stringify({
          items: [],
          pagination: { page: 1, perPage: 50, total: 0, totalPages: 0 },
        }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    await client.listSessions({
      status: 'running',
      tenantId: 'tenant-e2e',
      projectId: 'project-e2e',
      taskId: 'task-1',
      page: 2,
      perPage: 50,
    });

    const [url] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe(
      'http://example.test/api/v1/sessions?status=running&tenant_id=tenant-e2e&project_id=project-e2e&task_id=task-1&page=2&perPage=50',
    );
  });

  it('serializes listTasks filters with REST query names', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () =>
        JSON.stringify({
          tasks: [],
          total: 0,
        }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    await client.listTasks({
      status: 'running',
      loopType: 'CUSTOM',
      workspacePath: '/workspaces/agent-harbor',
      limit: 25,
      offset: 50,
    });

    const [url] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe(
      'http://example.test/api/v1/tasks?status=running&loop_type=CUSTOM&workspace_path=%2Fworkspaces%2Fagent-harbor&limit=25&offset=50',
    );
  });

  it('normalizes session list wire fields for WebUI clients', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () =>
        JSON.stringify({
          items: [
            {
              id: 'session-1',
              tenant_id: 'tenant-1',
              project_id: 'project-1',
              status: 'running',
              started_at: '2026-06-19T14:01:42.035589008Z',
              task: {
                prompt: 'Review the authentication boundary',
                labels: { role: 'security' },
              },
              agent: {
                agent: { software: 'codex', version: '5' },
                settings: { effort: 'high' },
              },
              vcs: {
                repo_url: 'https://github.com/example/platform.git',
                branch: 'dev',
                commit: null,
              },
              runtime: { type: 'devcontainer' },
              agentfs_branch_id: 'branch-1',
              base_snapshot: { kind: 'snapshot', id: 'base', contentId: 'ah1s:b3:base:1' },
              head_snapshot: { kind: 'snapshot', id: 'head', contentId: 'ah1s:b3:head:1' },
              links: {
                self: '/api/v1/sessions/session-1',
                events: '/api/v1/sessions/session-1/events',
                logs: '/api/v1/sessions/session-1/logs',
              },
            },
          ],
          nextPage: '/api/v1/sessions?page=2&perPage=1',
          total: 2,
        }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const response = await client.listSessions({ perPage: 1 });
    const session = response.items[0];

    expect(response.total).toBe(2);
    expect(response.pagination.total).toBe(2);
    expect(response.pagination.perPage).toBe(1);
    expect(response.nextPage).toBe('/api/v1/sessions?page=2&perPage=1');
    expect(session?.prompt).toBe('Review the authentication boundary');
    expect(session?.createdAt).toBe('2026-06-19T14:01:42.035589008Z');
    expect(session?.tenantId).toBe('tenant-1');
    expect(session?.projectId).toBe('project-1');
    expect(session?.agent.type).toBe('codex');
    expect(session?.agent.version).toBe('5');
    expect(session?.agentfsBranchId).toBe('branch-1');
    expect(session?.baseSnapshot?.id).toBe('base');
    expect(session?.headSnapshot?.id).toBe('head');
  });

  it('normalizes single session wire fields', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () =>
        JSON.stringify({
          id: 'session-2',
          status: 'completed',
          started_at: '2026-06-19T15:01:42Z',
          task: { prompt: 'Inspect credentials storage' },
          agent: { agent: { software: 'claude-code', version: 'latest' } },
          vcs: { repo_url: null, branch: null, commit: null },
          runtime: { type: 'local' },
          links: {
            self: '/api/v1/sessions/session-2',
            events: '/api/v1/sessions/session-2/events',
            logs: '/api/v1/sessions/session-2/logs',
          },
        }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const session = await client.getSession('session-2');

    expect(session.prompt).toBe('Inspect credentials storage');
    expect(session.createdAt).toBe('2026-06-19T15:01:42Z');
    expect(session.agent.type).toBe('claude-code');
  });

  it('fetches starting-point branch-maintenance status without normalizing nested wire fields', async () => {
    const body = {
      configuredTrackedRefs: [
        {
          project: 'agent-harbor',
          'repo-url': 'https://github.com/agent-harbor/core.git',
          ref: 'refs/heads/main',
          'execution-environments': [
            {
              kind: 'devcontainer',
              name: 'default',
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
            repo_url: 'https://github.com/agent-harbor/core.git',
            ref_name: 'refs/heads/main',
            environment: { kind: 'devcontainer', name: 'default' },
            architecture: { os: 'linux', arch: 'x86_64', variant: null },
            artifact_kind: 'oci-image',
          },
          in_flight: null,
          last_result: {
            outcome: 'built',
            trigger: 'manual',
            resolved_source_commit: 'commit-1',
            artifact: {
              artifact_identity: 'artifact:agent-harbor',
              resolved_source_commit: 'commit-1',
              source_ref: 'refs/heads/main',
              created_at: '2026-07-05T10:01:00Z',
            },
            previous_valid_artifact: null,
            message: 'Layer-4 artifact built',
            completed_at: '2026-07-05T10:02:00Z',
          },
          previous_valid_artifact: null,
          next_retry_at: null,
          consecutive_failures: 0,
        },
      ],
      count: 1,
    } satisfies BranchMaintenanceStatusResponse;
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () => JSON.stringify(body),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const response = await client.getStartingPointBranchMaintenanceStatus();

    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe('http://example.test/api/v1/starting-points/branch-maintenance/status');
    expect(init.method).toBeUndefined();
    expect(response).toEqual(body);
    expect(response.configuredTrackedRefs[0]?.['repo-url']).toBe(
      'https://github.com/agent-harbor/core.git',
    );
    expect(
      response.configuredTrackedRefs[0]?.['execution-environments'][0]?.['artifact-kind'],
    ).toBe('oci-image');
    expect(response.statuses[0]?.last_result?.artifact?.artifact_identity).toBe(
      'artifact:agent-harbor',
    );
  });

  it('fetches starting-point image GC status as a read-only GET', async () => {
    const body = {
      activeImageArtifactCount: 1,
      activeProviderNativeReferenceCount: 1,
      missingProviderNativeReferenceCount: 0,
      groups: [
        {
          artifactKind: 'oci-image',
          provider: 'oci',
          count: 1,
          providerNativeReferenceCount: 1,
          missingProviderNativeReferenceCount: 0,
          totalSizeBytes: 4096,
          totalActualSizeBytes: 2048,
          totalLogicalSizeBytes: 8192,
          totalCloudStorageCostMicros: 0,
          artifacts: [
            {
              startingPointId: 'sp-layer4-main',
              repoUrl: 'https://github.com/agent-harbor/core.git',
              recordKind: 'clean-build',
              artifactKind: 'oci-image',
              artifactIdentity: 'artifact:layer4-main',
              parentArtifactIdentity: 'artifact:parent',
              provider: 'oci',
              providerReference: 'registry.example/core:main',
              providerMetadata: { layer: '4' },
              resolvedSourceCommit: 'commit-1',
              sourceRef: 'refs/heads/main',
              recipeCacheKey: 'recipe-main',
              retentionClass: 'cache',
              sizeBytes: 4096,
              actualSizeBytes: 2048,
              logicalSizeBytes: 8192,
              cloudStorageCostMicros: null,
              artifactCreatedAt: '2026-07-05T10:01:00Z',
              artifactLastUsedAt: null,
              artifactUseCount: 0,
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
        runId: 'reconcile-run-1',
        source: 'daemon-startup',
        startedAt: '2026-07-05T10:00:00Z',
        finishedAt: '2026-07-05T10:00:01Z',
        dryRun: false,
        adoptedInFlightBuilds: 1,
        deletedOrphanedCloudImages: 2,
        staleLocksRemoved: 3,
        partialFinalizationsRemoved: 4,
        staleCreateIntentsRemoved: 5,
        reclaimedCloudStorageCostMicros: 6,
      },
    } satisfies StartingPointImageGcStatusResponse;
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () => JSON.stringify(body),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const response = await client.getStartingPointImageGcStatus();

    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe('http://example.test/api/v1/starting-points/gc/status');
    expect(init.method).toBeUndefined();
    expect(response).toEqual(body);
    expect(response.groups[0]?.artifacts[0]?.providerReference).toBe('registry.example/core:main');
    expect(response.intentTracking.unfinishedByProvider[0]?.provider).toBe('aws-ec2');
    expect(response.lastReconciliation.status).toBe('succeeded');
    expect(response.lastReconciliation.staleLocksRemoved).toBe(3);
  });

  it('logs retryable EventSource errors as warnings', () => {
    globalThis.EventSource = TestEventSource as unknown as typeof EventSource;
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    const client = new ApiClient({ baseUrl: 'http://example.test/api/v1' });

    const source = client.subscribeToSessionEvents('session-1', vi.fn());
    expect(source).toBe(TestEventSource.instances[0]);

    TestEventSource.instances[0]!.readyState = TestEventSource.CONNECTING;
    TestEventSource.instances[0]!.onerror?.(new Event('error'));

    expect(warn).toHaveBeenCalledWith(
      'SSE connection interrupted; EventSource will retry:',
      expect.any(Event),
    );
    expect(error).not.toHaveBeenCalled();

    TestEventSource.instances[0]!.readyState = TestEventSource.CLOSED;
    TestEventSource.instances[0]!.onerror?.(new Event('error'));

    expect(error).toHaveBeenCalledWith('SSE connection closed with error:', expect.any(Event));
  });

  // ===========================================================================
  // Browser cookie-session auth flow
  // ===========================================================================
  describe('browser cookie-session auth', () => {
    function okJson(body: unknown) {
      return {
        ok: true,
        status: 200,
        headers: new Headers({ 'content-type': 'application/json' }),
        text: async () => JSON.stringify(body),
      };
    }

    it('sends core draft and task mutations through the hosted cookie-session CSRF transport', async () => {
      const draft = {
        id: 'draft-1',
        prompt: 'Prepare the production rollout',
        repo: { mode: 'none' as const },
        agents: [{ type: 'codex', version: 'latest', instances: 1 }],
        runtime: { type: 'local' as const },
        delivery: { mode: 'pr' as const },
        createdAt: '2026-08-24T10:00:00Z',
        updatedAt: '2026-08-24T10:00:00Z',
      };
      const responses = [
        okJson(draft),
        okJson({ ...draft, prompt: 'Launch the production rollout' }),
        { ok: true, status: 204, headers: new Headers(), text: async () => '' },
        okJson({
          task_id: 'task-1',
          session_ids: ['session-1'],
          status: 'queued',
          links: {
            self: '/api/v1/tasks/task-1',
            events: '/api/v1/tasks/task-1/events',
            logs: '/api/v1/tasks/task-1/logs',
          },
        }),
      ];
      const fetchMock = vi.fn().mockImplementation(async () => responses.shift());
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: {
          'X-Client-Trace': 'browser-dashboard',
          'X-AH-Team': 'team-1',
        },
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', {
        cookie: '__Host-ah_csrf=csrf%2Ftoken%2Bfor%20owner; unrelated=value',
      });

      await client.createDraft({
        prompt: draft.prompt,
        repo: draft.repo,
        agents: draft.agents,
        runtime: draft.runtime,
        delivery: draft.delivery,
      });
      await client.updateDraft(draft.id, { prompt: 'Launch the production rollout' });
      await client.deleteDraft(draft.id);
      await client.createTask({
        prompt: 'Launch the production rollout',
        repo: { mode: 'none' },
        agents: [{ type: 'codex', version: 'latest' }],
        runtime: { type: 'local' },
        output: { format: 'stream-json', flavor: 'ah' },
      });

      expect(fetchMock).toHaveBeenCalledTimes(4);
      expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
        'https://agent-harbor.com/api/v1/drafts',
        'https://agent-harbor.com/api/v1/drafts/draft-1',
        'https://agent-harbor.com/api/v1/drafts/draft-1',
        'https://agent-harbor.com/api/v1/tasks',
      ]);
      expect(fetchMock.mock.calls.map(([, init]) => init.method)).toEqual([
        'POST',
        'PUT',
        'DELETE',
        'POST',
      ]);
      for (const [, init] of fetchMock.mock.calls) {
        const headers = new Headers(init.headers);
        expect(headers.get('X-CSRF-Token')).toBe('csrf/token+for owner');
        expect(init.credentials).toBe('include');
        expect(headers.get('Content-Type')).toBe('application/json');
        expect(headers.get('X-Client-Trace')).toBe('browser-dashboard');
        expect(headers.get('X-AH-Team')).toBe('team-1');
      }
      expect(JSON.parse(fetchMock.mock.calls[0]![1].body as string)).toEqual({
        prompt: draft.prompt,
        repo: { mode: 'none' },
        agents: draft.agents,
        runtime: { type: 'local' },
        delivery: { mode: 'pr' },
      });
      expect(JSON.parse(fetchMock.mock.calls[1]![1].body as string)).toEqual({
        prompt: 'Launch the production rollout',
      });
      expect(JSON.parse(fetchMock.mock.calls[3]![1].body as string)).toEqual({
        prompt: 'Launch the production rollout',
        repo: { mode: 'none' },
        agents: [{ type: 'codex', version: 'latest' }],
        runtime: { type: 'local' },
        output: { format: 'stream-json', flavor: 'ah' },
      });
    });

    it('includes browser cookies on core GET, HEAD, and OPTIONS reads without CSRF', async () => {
      const responses = [
        okJson({ items: [] }),
        { ok: true, status: 200, headers: new Headers(), text: async () => '' },
        { ok: true, status: 204, headers: new Headers(), text: async () => '' },
      ];
      const fetchMock = vi.fn().mockImplementation(async () => responses.shift());
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: {
          'X-Client-Trace': 'browser-dashboard',
          'X-AH-Team': 'team-2',
        },
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=read-token' });
      const transport = client as unknown as {
        request<T>(endpoint: string, options?: RequestInit): Promise<T>;
      };

      await client.listDrafts();
      await transport.request('/probe', { method: 'HEAD' });
      await transport.request('/probe', { method: 'OPTIONS' });

      expect(fetchMock.mock.calls.map(([, init]) => init.method)).toEqual([
        undefined,
        'HEAD',
        'OPTIONS',
      ]);
      for (const [, init] of fetchMock.mock.calls) {
        const headers = new Headers(init.headers);
        expect(init.credentials).toBe('include');
        expect(headers.get('X-CSRF-Token')).toBeNull();
        expect(headers.get('X-Client-Trace')).toBe('browser-dashboard');
        expect(headers.get('X-AH-Team')).toBe('team-2');
      }
    });

    it('keeps cookie CSRF and required credentials authoritative while preserving custom headers', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ accepted: true }));
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: {
          Authorization: 'Bearer configured-token',
          'X-AH-Team': 'configured-team',
          'X-Configured': 'configured-value',
        },
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=cookie%2Fcsrf' });
      const transport = client as unknown as {
        request<T>(endpoint: string, options?: RequestInit): Promise<T>;
      };

      await transport.request('/drafts', {
        method: 'POST',
        credentials: 'omit',
        headers: {
          'X-CSRF-Token': 'caller-supplied-csrf',
          'X-AH-Team': 'request-team',
          'X-Request': 'request-value',
        },
        body: '{}',
      });

      const [, init] = fetchMock.mock.calls[0]!;
      const headers = new Headers(init.headers);
      expect(init.credentials).toBe('include');
      expect(headers.get('X-CSRF-Token')).toBe('cookie/csrf');
      expect(headers.get('Authorization')).toBe('Bearer configured-token');
      expect(headers.get('X-AH-Team')).toBe('request-team');
      expect(headers.get('X-Configured')).toBe('configured-value');
      expect(headers.get('X-Request')).toBe('request-value');
    });

    it('preserves Headers and tuple RequestInit headers with security precedence intact', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ accepted: true }));
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: {
          Authorization: 'Bearer configured-token',
          'X-AH-Team': 'configured-team',
          'X-Configured': 'configured-value',
        },
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=cookie%2Fcsrf' });
      const transport = client as unknown as {
        request<T>(endpoint: string, options?: RequestInit): Promise<T>;
      };

      await transport.request('/headers-object', {
        method: 'POST',
        credentials: 'omit',
        headers: new Headers({
          'X-CSRF-Token': 'headers-object-csrf',
          'X-AH-Team': 'headers-object-team',
          'X-Headers-Object': 'preserved',
        }),
        body: '{}',
      });
      await transport.request('/headers-tuples', {
        method: 'POST',
        credentials: 'same-origin',
        headers: [
          ['X-CSRF-Token', 'tuple-csrf'],
          ['X-AH-Team', 'tuple-team'],
          ['X-Headers-Tuple', 'preserved'],
        ],
        body: '{}',
      });

      expect(fetchMock).toHaveBeenCalledTimes(2);
      const objectHeaders = new Headers(fetchMock.mock.calls[0]![1].headers);
      const tupleHeaders = new Headers(fetchMock.mock.calls[1]![1].headers);
      expect(fetchMock.mock.calls[0]![1].credentials).toBe('include');
      expect(fetchMock.mock.calls[1]![1].credentials).toBe('include');
      expect(objectHeaders.get('X-CSRF-Token')).toBe('cookie/csrf');
      expect(tupleHeaders.get('X-CSRF-Token')).toBe('cookie/csrf');
      expect(objectHeaders.get('X-AH-Team')).toBe('headers-object-team');
      expect(tupleHeaders.get('X-AH-Team')).toBe('tuple-team');
      expect(objectHeaders.get('X-Headers-Object')).toBe('preserved');
      expect(tupleHeaders.get('X-Headers-Tuple')).toBe('preserved');
      for (const headers of [objectHeaders, tupleHeaders]) {
        expect(headers.get('Authorization')).toBe('Bearer configured-token');
        expect(headers.get('X-Configured')).toBe('configured-value');
        expect(headers.get('Content-Type')).toBe('application/json');
      }
    });

    it('applies the hosted contract to raw reads and byte mutations', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValueOnce(
          new Response('feedback bytes', {
            status: 200,
            headers: { 'Content-Type': 'application/octet-stream' },
          }),
        )
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ task_id: 'task-raw' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
        );
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: {
          'X-Client-Trace': 'raw-dashboard',
          'X-AH-Team': 'team-raw',
        },
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=raw%2Fcsrf' });

      const feedback = await client.getFeedbackContent('task-raw', 'feedback-1', 'notes.txt');
      await client.stashSessionBuffer('session-raw', 41, 'src/main.rs', 'dirty bytes');

      expect(await feedback.text()).toBe('feedback bytes');
      const [, readInit] = fetchMock.mock.calls[0]!;
      const [, writeInit] = fetchMock.mock.calls[1]!;
      const readHeaders = new Headers(readInit.headers);
      const writeHeaders = new Headers(writeInit.headers);
      expect(readInit.credentials).toBe('include');
      expect(readHeaders.get('X-CSRF-Token')).toBeNull();
      expect(readHeaders.get('X-Client-Trace')).toBe('raw-dashboard');
      expect(readHeaders.get('X-AH-Team')).toBe('team-raw');
      expect(writeInit.method).toBe('POST');
      expect(writeInit.credentials).toBe('include');
      expect(writeHeaders.get('X-CSRF-Token')).toBe('raw/csrf');
      expect(writeHeaders.get('Content-Type')).toBe('application/octet-stream');
      expect(writeHeaders.get('X-Client-Trace')).toBe('raw-dashboard');
      expect(writeHeaders.get('X-AH-Team')).toBe('team-raw');
      expect(writeInit.body).toBe('dirty bytes');
    });

    it('preserves Accept and Range headers on specialized safe-response paths', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValueOnce(
          new Response('ahr bytes', {
            status: 200,
            headers: { 'Content-Type': 'application/vnd.ah.ahr' },
          }),
        )
        .mockResolvedValueOnce(
          new Response('stash bytes', {
            status: 206,
            headers: { 'Content-Range': 'bytes 0-4/10' },
          }),
        )
        .mockResolvedValueOnce(
          new Response('file bytes', {
            status: 206,
            headers: { 'Content-Range': 'bytes 4-8/10' },
          }),
        )
        .mockResolvedValueOnce(
          new Response('timestamp,usage\n2026-08-28,1\n', {
            status: 200,
            headers: { 'Content-Type': 'text/csv' },
          }),
        )
        .mockResolvedValueOnce(
          new Response('blob bytes', {
            status: 200,
            headers: { 'Content-Type': 'application/octet-stream' },
          }),
        )
        .mockResolvedValueOnce(
          new Response('branch bytes', {
            status: 206,
            headers: { 'Content-Range': 'bytes 9-12/20' },
          }),
        )
        .mockResolvedValueOnce(
          new Response('screenshot bytes', {
            status: 200,
            headers: { 'Content-Type': 'image/png' },
          }),
        );
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: {
          Authorization: 'Bearer raw-reader',
          'X-AH-Team': 'team-specialized',
        },
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=safe-read-token' });

      await client.downloadAgentFsBranchAhr('branch-1');
      await client.readStashedSessionBuffer('session-1', 42, 'src/lib.rs', 'bytes=0-4');
      await client.readSessionFile('session-1', 'src/lib.rs', { range: 'bytes=4-8' });
      await client.exportUsage('org-1', {
        startDate: '2026-08-01',
        endDate: '2026-08-28',
        format: 'csv',
      });
      await client.readAgentFsBlob('sha256', 'blob-hash');
      await client.readAgentFsBranchFile('branch-1', 'src/lib.rs', 'bytes=9-12');
      const screenshot = await client.getDesktopScreenshot('desktop/with slash');

      const requestHeaders = fetchMock.mock.calls.map(([, init]) => new Headers(init.headers));
      expect(requestHeaders[0]!.get('Accept')).toBe('application/vnd.ah.ahr');
      expect(requestHeaders[1]!.get('Range')).toBe('bytes=0-4');
      expect(requestHeaders[2]!.get('Range')).toBe('bytes=4-8');
      expect(requestHeaders[3]!.get('Content-Type')).toBeNull();
      expect(requestHeaders[4]!.get('Content-Type')).toBeNull();
      expect(requestHeaders[5]!.get('Range')).toBe('bytes=9-12');
      expect(await screenshot.text()).toBe('screenshot bytes');
      expect(fetchMock.mock.calls[6]![0]).toBe(
        'https://agent-harbor.com/api/v1/desktop-sessions/desktop%2Fwith%20slash/screenshot',
      );
      for (let index = 0; index < fetchMock.mock.calls.length; index += 1) {
        const init = fetchMock.mock.calls[index]![1];
        const headers = requestHeaders[index]!;
        expect(init.credentials).toBe('include');
        expect(headers.get('X-CSRF-Token')).toBeNull();
        expect(headers.get('Authorization')).toBe('Bearer raw-reader');
        expect(headers.get('X-AH-Team')).toBe('team-specialized');
      }
    });

    it('routes desktop screenshots through the configured authenticated fetch owner', async () => {
      const configuredFetch = vi.fn().mockResolvedValue(
        new Response('configured screenshot', {
          status: 200,
          headers: { 'Content-Type': 'image/png' },
        }),
      );
      const globalFetch = vi.fn().mockRejectedValue(new Error('global fetch bypassed owner'));
      vi.stubGlobal('fetch', globalFetch);
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: { 'X-AH-Team': 'team-screenshot' },
        fetch: configuredFetch as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=safe-read-token' });

      const screenshot = await client.getDesktopScreenshot('desktop/1');

      expect(await screenshot.text()).toBe('configured screenshot');
      expect(globalFetch).not.toHaveBeenCalled();
      expect(configuredFetch).toHaveBeenCalledTimes(1);
      const [url, init] = configuredFetch.mock.calls[0]!;
      const headers = new Headers(init.headers);
      expect(url).toBe('https://agent-harbor.com/api/v1/desktop-sessions/desktop%2F1/screenshot');
      expect(init.credentials).toBe('include');
      expect(headers.get('X-AH-Team')).toBe('team-screenshot');
      expect(headers.get('X-CSRF-Token')).toBeNull();
    });

    it('preserves Node bearer authentication without fabricating a CSRF token', async () => {
      const fetchMock = vi.fn().mockResolvedValue(
        okJson({
          task_id: 'task-node',
          session_ids: ['session-node'],
          status: 'queued',
          links: {
            self: '/api/v1/tasks/task-node',
            events: '/api/v1/tasks/task-node/events',
            logs: '/api/v1/tasks/task-node/logs',
          },
        }),
      );
      const client = new ApiClient({
        baseUrl: 'http://127.0.0.1:8080/api/v1',
        headers: { Authorization: 'Bearer cli-access-token' },
        fetch: fetchMock as unknown as typeof fetch,
      });

      await client.createTask({
        prompt: 'Run from the CLI',
        repo: { mode: 'none' },
        agents: [{ type: 'codex', version: 'latest' }],
        runtime: { type: 'local' },
        output: { format: 'stream-json', flavor: 'ah' },
      });

      const [, init] = fetchMock.mock.calls[0]!;
      const headers = new Headers(init.headers);
      expect(init.credentials).toBe('include');
      expect(headers.get('Authorization')).toBe('Bearer cli-access-token');
      expect(headers.get('X-CSRF-Token')).toBeNull();
    });

    it('preserves JSON, 204, empty, and API-error response behavior', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValueOnce(okJson({ value: 'json' }))
        .mockResolvedValueOnce({
          ok: true,
          status: 204,
          headers: new Headers(),
          text: async () => '',
        })
        .mockResolvedValueOnce({
          ok: true,
          status: 200,
          headers: new Headers(),
          text: async () => '',
        })
        .mockResolvedValueOnce(
          new Response(JSON.stringify({ error: 'forbidden' }), {
            status: 403,
            headers: { 'Content-Type': 'application/json' },
          }),
        );
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      const transport = client as unknown as {
        request<T>(endpoint: string, options?: RequestInit): Promise<T>;
      };

      await expect(transport.request('/json')).resolves.toEqual({ value: 'json' });
      await expect(transport.request('/no-content')).resolves.toBeUndefined();
      await expect(transport.request('/empty')).resolves.toBeUndefined();
      await expect(transport.request('/forbidden')).rejects.toMatchObject({ status: 403 });
    });

    it('keeps direct fetch ownership inside the shared authenticated transport', () => {
      const source = readFileSync(new URL('./client.ts', import.meta.url), 'utf8');

      expect(source.match(/this\.fetchFn\(/g)).toHaveLength(1);
      expect(source.match(/(?<![.\w])fetch\s*\(/g)).toHaveLength(1);
      expect(source).not.toMatch(/\b(?:globalThis|window)\.fetch\s*\(/);
      expect(source).toContain('private async fetchUrl(');
      expect(source).toContain("credentials: 'include'");
      expect(source).toContain(
        'const response = await this.fetchResponse(endpoint, options, true)',
      );
      expect(source).toContain('const response = await this.fetchResponse(endpoint, options)');
    });

    it('signinBrowser sends clientType:"browser", credentials:include, and returns only the user (no bearer)', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValue(okJson({ user: { id: 'u-1', email: 'a@b.co', name: 'A' } }));
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });

      const res = await client.signinBrowser({ email: 'a@b.co', password: 'Secret1x' });

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/auth/signin');
      expect(init.method).toBe('POST');
      expect(init.credentials).toBe('include');
      expect(JSON.parse(init.body as string)).toEqual({
        email: 'a@b.co',
        password: 'Secret1x',
        clientType: 'browser',
      });
      // The response carries ONLY the identity — never a long-lived bearer token.
      expect(res).toEqual({ user: { id: 'u-1', email: 'a@b.co', name: 'A' } });
      expect((res as unknown as Record<string, unknown>)['accessToken']).toBeUndefined();
      expect((res as unknown as Record<string, unknown>)['refreshToken']).toBeUndefined();
    });

    it('attaches the X-CSRF-Token header from the readable __Host-ah_csrf cookie on mutating cookie-session calls', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ message: 'joined', orgId: 'org-1' }));
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });

      // Simulate the JS-readable CSRF mirror cookie set at login. The client
      // reads `document.cookie`; this test runs in Node, so stub a document.
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=csrf-secret-123; other=x' });

      await client.acceptInvitation('tok-xyz');

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/auth/invite/tok-xyz/accept');
      expect(init.method).toBe('POST');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('csrf-secret-123');

      vi.unstubAllGlobals();
    });

    it('verifyEmail issues a GET to the token path and omits the CSRF header (non-mutating)', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ message: 'Email verified' }));
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=csrf-secret-123' });

      await client.verifyEmail('verify-tok');

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/auth/verify-email/verify-tok');
      expect(init.method).toBe('GET');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBeNull();

      vi.unstubAllGlobals();
    });

    it('oauthStartUrl builds the provider start URL for a top-level navigation', () => {
      const client = new ApiClient({ baseUrl: 'http://example.test/api/v1' });
      expect(client.oauthStartUrl('github')).toBe(
        'http://example.test/api/v1/auth/oauth/github/start',
      );
    });

    it('createOrg POSTs the org payload via the cookie-session + CSRF transport', async () => {
      const fetchMock = vi.fn().mockResolvedValue(
        okJson({
          id: 'org-9',
          name: 'Acme Corp',
          slug: 'acme-corp',
          plan: 'free',
          createdAt: '2026-01-01T00:00:00.000Z',
        }),
      );
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=onboard-csrf' });

      const res = await client.createOrg({ name: 'Acme Corp', slug: 'acme-corp', plan: 'free' });

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs');
      expect(init.method).toBe('POST');
      // Mutating call on the cookie-session model: ambient cookies + CSRF echo.
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('onboard-csrf');
      expect(JSON.parse(init.body as string)).toEqual({
        name: 'Acme Corp',
        slug: 'acme-corp',
        plan: 'free',
      });
      expect(res.id).toBe('org-9');
      expect(res.plan).toBe('free');

      vi.unstubAllGlobals();
    });

    it('inviteMembers POSTs to the org invitations path with the CSRF header', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ message: '1 invitation(s) sent' }));
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=invite-csrf' });

      await client.inviteMembers('org 9', {
        invitations: [{ email: 'teammate@example.com', role: 'operator' }],
      });

      const [url, init] = fetchMock.mock.calls[0]!;
      // The orgId is URL-encoded into the path.
      expect(url).toBe('http://example.test/api/v1/orgs/org%209/invitations');
      expect(init.method).toBe('POST');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('invite-csrf');
      expect(JSON.parse(init.body as string)).toEqual({
        invitations: [{ email: 'teammate@example.com', role: 'operator' }],
      });

      vi.unstubAllGlobals();
    });

    // -------------------------------------------------------------------------
    // M5 Team Management — all team/invitation calls ride the cookie-session +
    // CSRF transport (no bearer) and hit the M4 backend routes verbatim.
    // -------------------------------------------------------------------------

    it('listMembers GETs the org members path over the cookie session (no CSRF on GET)', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValue(
          okJson([{ userId: 'u-1', email: 'a@b.co', name: 'Alice', role: 'admin', joinedAt: 'x' }]),
        );
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=team-csrf' });

      const res = await client.listMembers('org 1');

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs/org%201/members');
      expect(init.method ?? 'GET').toBe('GET');
      expect(init.credentials).toBe('include');
      // A read is non-mutating: no CSRF header is attached.
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBeNull();
      expect(res).toHaveLength(1);
      expect(res[0]!.role).toBe('admin');

      vi.unstubAllGlobals();
    });

    it('changeMemberRole PATCHes the member path with the CSRF header and role body', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValue(
          okJson({ userId: 'u-2', email: 'b@b.co', name: 'Bob', role: 'operator', joinedAt: 'x' }),
        );
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=role-csrf' });

      const res = await client.changeMemberRole('org-1', 'u-2', { role: 'operator' });

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs/org-1/members/u-2');
      expect(init.method).toBe('PATCH');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('role-csrf');
      expect(JSON.parse(init.body as string)).toEqual({ role: 'operator' });
      expect(res.role).toBe('operator');

      vi.unstubAllGlobals();
    });

    it('removeMember DELETEs the member path with the CSRF header', async () => {
      const fetchMock = vi.fn().mockResolvedValue({
        ok: true,
        status: 204,
        headers: new Headers(),
        text: async () => '',
      });
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=remove-csrf' });

      await client.removeMember('org-1', 'u-3');

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs/org-1/members/u-3');
      expect(init.method).toBe('DELETE');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('remove-csrf');

      vi.unstubAllGlobals();
    });

    it('listInvitations GETs the team invitations path over the cookie session', async () => {
      const fetchMock = vi
        .fn()
        .mockResolvedValue(
          okJson([
            { id: 'inv-1', email: 'p@b.co', role: 'viewer', expiresAt: 'x', createdAt: 'y' },
          ]),
        );
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });

      const res = await client.listInvitations('org-1');

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs/org-1/team/invitations');
      expect(init.method ?? 'GET').toBe('GET');
      expect(init.credentials).toBe('include');
      expect(res[0]!.id).toBe('inv-1');
    });

    it('sendInvitation POSTs to the team invitations path with the CSRF header', async () => {
      const fetchMock = vi.fn().mockResolvedValue(
        okJson({
          id: 'inv-9',
          email: 'new@b.co',
          role: 'operator',
          token: 'raw-accept-token',
          expiresAt: 'x',
          createdAt: 'y',
        }),
      );
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=send-csrf' });

      const res = await client.sendInvitation('org-1', { email: 'new@b.co', role: 'operator' });

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs/org-1/team/invitations');
      expect(init.method).toBe('POST');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('send-csrf');
      expect(JSON.parse(init.body as string)).toEqual({ email: 'new@b.co', role: 'operator' });
      expect(res.id).toBe('inv-9');
      // The raw accept token is surfaced ONLY on the create response.
      expect(res.token).toBe('raw-accept-token');

      vi.unstubAllGlobals();
    });

    it('revokeInvitation DELETEs the team invitation path with the CSRF header', async () => {
      const fetchMock = vi.fn().mockResolvedValue({
        ok: true,
        status: 204,
        headers: new Headers(),
        text: async () => '',
      });
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=revoke-csrf' });

      await client.revokeInvitation('org-1', 'inv-9');

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/orgs/org-1/team/invitations/inv-9');
      expect(init.method).toBe('DELETE');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('revoke-csrf');

      vi.unstubAllGlobals();
    });

    it('mints a BYO executor token over the authenticated CSRF transport', async () => {
      const response = {
        executor_id: 'byo-0123456789abcdef-workstation',
        bootstrap_token: 'single-use-secret',
        expires_at_unix: 1_800_000_000,
        fleet_url: 'https://exec.agent-harbor.com:443',
      };
      const fetchMock = vi.fn().mockResolvedValue(okJson(response));
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=executor-csrf' });

      const result = await client.mintByoExecutorToken({
        executor_id: 'workstation',
        expires_in_seconds: 600,
      });

      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/executors/bootstrap-token');
      expect(init.method).toBe('POST');
      expect(init.credentials).toBe('include');
      expect(new Headers(init.headers).get('X-CSRF-Token')).toBe('executor-csrf');
      expect(JSON.parse(init.body as string)).toEqual({
        executor_id: 'workstation',
        expires_in_seconds: 600,
      });
      expect(result).toEqual(response);

      vi.unstubAllGlobals();
    });
  });
});

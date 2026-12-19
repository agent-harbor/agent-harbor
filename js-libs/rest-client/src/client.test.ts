/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { randomUUID } from 'node:crypto';
import { mkdirSync, statSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient, SELECTED_TEAM_QUERY_PARAM } from './client.js';
import { readSpendApprovalRefusal } from './errors.js';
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

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/rest-client');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function testLogHint(path: string): string {
  return `test log: ${path} (${statSync(path).size} bytes)`;
}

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
      'http://example.test/api/v1/sessions?status=running&org_id=tenant-e2e&project_id=project-e2e&task_id=task-1&page=2&perPage=50',
    );
  });

  // HSS4 (specs/Hub-Synced-Session-Search.md): the search box sends the query
  // text as `q` and its limit; the request carries the caller's abort signal so
  // a newer query can cancel an older one.
  it('searches sessions with q and limit, passing the abort signal', async () => {
    const body = { query: 'agent:codex flaky', hits: [], total_hits: 0, elapsed_ms: 3 };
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
    const controller = new AbortController();

    const response = await client.searchSessions(
      { q: 'agent:codex "flaky test"', limit: 20 },
      controller.signal,
    );
    await client.searchSessions({ q: 'x', agent: 'codex' });

    expect(response).toEqual(body);
    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe(
      'http://example.test/api/v1/search/sessions?q=agent%3Acodex+%22flaky+test%22&limit=20',
    );
    expect(init?.signal).toBe(controller.signal);
    const [agentUrl] = fetchMock.mock.calls[1] ?? [];
    expect(agentUrl).toBe('http://example.test/api/v1/search/sessions?q=x&agent=codex');
  });

  it('lists the registered executors from GET /executors', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () => JSON.stringify({ items: [{ id: 'gpu-server-002' }], total: 1 }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const executors = await client.listRegisteredExecutors();

    expect(executors.items.map(e => e.id)).toEqual(['gpu-server-002']);
    const [url] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe('http://example.test/api/v1/executors');
  });

  // NI-OD6 (specs/Session-Activity-States.md § Abandoning a session is
  // deleting it): the deletion carries the operator's reason as its JSON body,
  // and sends no body without one.
  it('sends the reason of a session deletion as its DELETE body', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers(),
      text: async () => '',
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    await client.cancelSession('child-1', 'superseded by the other attempt');
    await client.cancelSession('child-2');

    const [withUrl, withInit] = fetchMock.mock.calls[0] ?? [];
    expect(withUrl).toBe('http://example.test/api/v1/sessions/child-1');
    expect(withInit?.method).toBe('DELETE');
    expect(JSON.parse(String(withInit?.body))).toEqual({
      reason: 'superseded by the other attempt',
    });
    const [withoutUrl, withoutInit] = fetchMock.mock.calls[1] ?? [];
    expect(withoutUrl).toBe('http://example.test/api/v1/sessions/child-2');
    expect(withoutInit?.method).toBe('DELETE');
    expect(withoutInit?.body).toBeUndefined();
  });

  // specs/REST-Service/API.md § Viewing heartbeat: a PUT to the session's
  // `viewing` path with no body, answered `204 No Content`.
  it('sends the viewing heartbeat as a bodiless PUT', async () => {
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

    await expect(client.putSessionViewing('sess/1')).resolves.toBeUndefined();

    const [url, init] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe('http://example.test/api/v1/sessions/sess%2F1/viewing');
    expect(init?.method).toBe('PUT');
    expect(init?.body).toBeUndefined();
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
              agentharborfs_branch_id: 'branch-1',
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
    expect(session?.agentharborfsBranchId).toBe('branch-1');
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

  it('keeps the context-reconstruction annotation of a session restored by replay', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () =>
        JSON.stringify({
          id: 'session-3',
          status: 'queued',
          createdAt: '2026-10-18T07:00:00Z',
          task: { prompt: 'first user turn\n\ncontinue' },
          agent: { agent: { software: 'agy', version: 'latest' } },
          vcs: {},
          runtime: { type: 'local' },
          links: {
            self: '/api/v1/sessions/session-3',
            events: '/api/v1/sessions/session-3/events',
            logs: '/api/v1/sessions/session-3/logs',
          },
          contextReconstruction: 'replay',
          contextReconstructionWarning: 'AntiGravity cannot resume a restored session',
        }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const session = await client.getSession('session-3');

    expect(session.contextReconstruction).toBe('replay');
    expect(session.contextReconstructionWarning).toBe(
      'AntiGravity cannot resume a restored session',
    );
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

  it('preserves decimal link-span nanoseconds across the SSE JSON boundary', () => {
    globalThis.EventSource = TestEventSource as unknown as typeof EventSource;
    const onEvent = vi.fn();
    const client = new ApiClient({ baseUrl: 'http://example.test/api/v1' });
    const source = client.subscribeToSessionEvents(
      'session-1',
      onEvent,
    ) as unknown as TestEventSource;
    const timestamp = '1784203800000000200';
    const payload = JSON.stringify({
      type: 'link_spans',
      source: 0,
      spans: [],
      timestamp,
    });
    const listener = source.addEventListener.mock.calls.find(
      ([type]) => type === 'session',
    )?.[1] as ((event: MessageEvent<string>) => void) | undefined;
    const logPath = writeTestLog(
      'rest-client-link-spans-sse-nanoseconds',
      `payload=${payload}\nlistener_registered=${String(listener !== undefined)}\n`,
    );
    const hint = testLogHint(logPath);

    expect(listener, hint).toBeDefined();
    listener?.({ data: payload } as MessageEvent<string>);
    expect(onEvent, hint).toHaveBeenCalledWith(
      expect.objectContaining({ type: 'link_spans', timestamp }),
    );
  });

  it('propagates selected team through every raw fetch and native browser URL transport', async () => {
    const team = '33333333-3333-4333-8333-333333333333';
    const fetchMock = vi.fn(async (input: string | URL | Request, _init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/stash') && !url.includes('read-only')) {
        return new Response(JSON.stringify({ task_id: 'task-cross-org' }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      return new Response('selected-team-raw-body', {
        status: 200,
        headers: {
          'content-type': 'application/octet-stream',
          'x-ah-session-id': 'session-cross-org',
        },
      });
    });
    const client = new ApiClient({
      baseUrl: 'https://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });
    client.setActiveTeam(team);

    await client.exportConversationDocument('session-cross-org', 'html');
    await client.exportUsage('org-cross', {
      startDate: '2026-07-01',
      endDate: '2026-07-31',
      format: 'csv',
    });
    await client.readAgentHarborFsBlob('blake3', 'hash-cross', 'share-token');
    await client.downloadAgentHarborFsBranchAhr('branch-cross', { includeSnapshot: 'full' });
    await client.downloadAgentHarborFsSnapshotAhr('snapshot-cross', { includeSnapshot: 'slim' });
    await client.stashSessionBuffer('session-cross-org', 41, 'src/main.rs', 'dirty');
    await client.readStashedSessionBuffer('session-cross-org', 41, 'read-only', 'bytes=0-3');
    await client.readAgentHarborFsBranchFile('branch-cross', 'src/main.rs', 'bytes=0-3');
    await client.readSessionFile('session-cross-org', 'src/main.rs', {
      range: 'bytes=0-3',
      snapshotId: 'snapshot-cross',
    });
    await client.getDesktopScreenshot('desktop/cross');

    expect(fetchMock).toHaveBeenCalledTimes(10);
    for (const [, init] of fetchMock.mock.calls) {
      expect(new Headers(init?.headers).get('X-AH-Team')).toBe(team);
    }

    const eventsUrl = new URL(client.getSessionEventsUrl('session/cross'));
    expect(eventsUrl.pathname).toBe('/api/v1/sessions/session%2Fcross/events');
    expect(eventsUrl.searchParams.get(SELECTED_TEAM_QUERY_PARAM)).toBe(team);

    const terminalUrl = new URL(
      client.getSessionTerminalWsUrl('session/cross', { observer: true }),
    );
    expect(terminalUrl.protocol).toBe('wss:');
    expect(terminalUrl.searchParams.get('mode')).toBe('observer');
    expect(terminalUrl.searchParams.get(SELECTED_TEAM_QUERY_PARAM)).toBe(team);
    // Interactive unless the viewer may only watch, which the server decides.
    const interactiveUrl = new URL(client.getSessionTerminalWsUrl('session/cross'));
    expect(interactiveUrl.searchParams.get('mode')).toBe('auto');
    expect(interactiveUrl.searchParams.get(SELECTED_TEAM_QUERY_PARAM)).toBe(team);

    const usageUrl = new URL(
      client.getUsageExportUrl('org-cross', {
        startDate: '2026-07-01',
        endDate: '2026-07-31',
        format: 'csv',
      }),
    );
    expect(usageUrl.searchParams.get('startDate')).toBe('2026-07-01');
    expect(usageUrl.searchParams.get('endDate')).toBe('2026-07-31');
    expect(usageUrl.searchParams.get('format')).toBe('csv');
    expect(usageUrl.searchParams.get(SELECTED_TEAM_QUERY_PARAM)).toBe(team);

    const invoiceUrl = new URL(client.getInvoicePdfUrl('org-cross', 'invoice/cross'));
    expect(invoiceUrl.pathname).toBe('/api/v1/orgs/org-cross/invoices/invoice%2Fcross/pdf');
    expect(invoiceUrl.searchParams.get(SELECTED_TEAM_QUERY_PARAM)).toBe(team);

    globalThis.EventSource = TestEventSource as unknown as typeof EventSource;
    client.subscribeToSessionEvents('session/cross', vi.fn());
    expect(
      new URL(TestEventSource.instances[0]!.url).searchParams.get(SELECTED_TEAM_QUERY_PARAM),
    ).toBe(team);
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
        headers: { 'X-Client-Trace': 'browser-dashboard' },
        fetch: fetchMock as unknown as typeof fetch,
      });
      client.setActiveTeam('team-1');
      vi.stubGlobal('document', {
        cookie: '__Host-ah_csrf=csrf%2Ftoken%2Bfor%20owner; unrelated=value',
      });

      const createdDraft = await client.createDraft({
        prompt: draft.prompt,
        repo: draft.repo,
        agents: draft.agents,
        runtime: draft.runtime,
        delivery: draft.delivery,
      });
      expect(createdDraft).toEqual(draft);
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

    it('includes browser cookies on core safe reads without attaching a CSRF header', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ items: [] }));
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        headers: { 'X-Client-Trace': 'browser-dashboard' },
        fetch: fetchMock as unknown as typeof fetch,
      });
      client.setActiveTeam('team-2');
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=read-token' });

      await client.listDrafts();

      const [url, init] = fetchMock.mock.calls[0]!;
      const headers = new Headers(init.headers);
      expect(url).toBe('https://agent-harbor.com/api/v1/drafts');
      expect(init.method).toBeUndefined();
      expect(init.credentials).toBe('include');
      expect(headers.get('X-CSRF-Token')).toBeNull();
      expect(headers.get('X-Client-Trace')).toBe('browser-dashboard');
      expect(headers.get('X-AH-Team')).toBe('team-2');
    });

    it('keeps cookie-derived CSRF and selected-team headers authoritative over request options', async () => {
      const fetchMock = vi.fn().mockResolvedValue(okJson({ accepted: true }));
      const client = new ApiClient({
        baseUrl: 'https://agent-harbor.com/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      client.setActiveTeam('team-authoritative');
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=cookie%2Fcsrf' });

      const transport = client as unknown as {
        request<T>(endpoint: string, options?: RequestInit): Promise<T>;
      };
      await transport.request('/drafts', {
        method: 'POST',
        credentials: 'omit',
        headers: {
          'X-CSRF-Token': 'caller-supplied-csrf',
          'X-AH-Team': 'caller-supplied-team',
        },
        body: '{}',
      });

      const [, init] = fetchMock.mock.calls[0]!;
      const headers = new Headers(init.headers);
      expect(init.credentials).toBe('include');
      expect(headers.get('X-CSRF-Token')).toBe('cookie/csrf');
      expect(headers.get('X-AH-Team')).toBe('team-authoritative');
    });

    it('applies the same hosted contract to raw reads and byte mutations', async () => {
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
        headers: { 'X-Client-Trace': 'raw-dashboard' },
        fetch: fetchMock as unknown as typeof fetch,
      });
      client.setActiveTeam('team-raw');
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
      expect(headers.get('Authorization')).toBe('Bearer cli-access-token');
      expect(headers.get('X-CSRF-Token')).toBeNull();
    });

    it('propagates the selected team across task, session, and executor reads and returns that team data', async () => {
      const teamA = '11111111-1111-4111-8111-111111111111';
      const teamB = '22222222-2222-4222-8222-222222222222';
      const fetchMock = vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
        const url = String(input);
        const headers = init?.headers as Record<string, string>;
        const team = headers['X-AH-Team'];
        const suffix = team === teamA ? 'a' : team === teamB ? 'b' : 'unscoped';
        if (url.includes('/tasks')) {
          return okJson({ tasks: [{ id: `task-${suffix}` }], total: 1 });
        }
        if (url.includes('/sessions')) {
          return okJson({ items: [{ id: `session-${suffix}` }], total: 1 });
        }
        return okJson({ total: 1, available: 1, byOs: { [suffix]: { total: 1, available: 1 } } });
      });
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });

      client.setActiveTeam(teamA);
      const teamATasks = await client.listTasks();
      const teamASessions = await client.listSessions();
      const teamAExecutors = await client.getExecutorSummary();
      client.setActiveTeam(teamB);
      const teamBTasks = await client.listTasks();
      const teamBSessions = await client.listSessions();
      const teamBExecutors = await client.getExecutorSummary();

      expect(client.getActiveTeam()).toBe(teamB);
      expect(teamATasks.tasks.map(task => task.id)).toEqual(['task-a']);
      expect(teamASessions.items.map(session => session.id)).toEqual(['session-a']);
      expect(teamAExecutors.byOs).toHaveProperty('a');
      expect(teamBTasks.tasks.map(task => task.id)).toEqual(['task-b']);
      expect(teamBSessions.items.map(session => session.id)).toEqual(['session-b']);
      expect(teamBExecutors.byOs).toHaveProperty('b');
      expect(
        fetchMock.mock.calls
          .slice(0, 3)
          .every(([, init]) => (init?.headers as Record<string, string>)['X-AH-Team'] === teamA),
      ).toBe(true);
      expect(
        fetchMock.mock.calls
          .slice(3)
          .every(([, init]) => (init?.headers as Record<string, string>)['X-AH-Team'] === teamB),
      ).toBe(true);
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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('csrf-secret-123');

      vi.unstubAllGlobals();
    });

    it('getInvitationDetails GETs the token path, without the CSRF header, and a 404 throws with its status', async () => {
      const details = {
        orgName: 'Acme Corp',
        orgSlug: 'acme',
        email: 'alice@example.com',
        role: 'member',
        expiresAt: '2026-12-31T00:00:00.000Z',
        status: 'pending',
      };
      const fetchMock = vi
        .fn()
        .mockResolvedValueOnce(okJson(details))
        .mockResolvedValueOnce({
          ok: false,
          status: 404,
          statusText: 'Not Found',
          headers: new Headers({ 'content-type': 'application/json' }),
          text: async () => JSON.stringify({ error: 'Invitation not found' }),
          json: async () => ({ error: 'Invitation not found' }),
        });
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=csrf-secret-123' });

      await expect(client.getInvitationDetails('tok/1')).resolves.toEqual(details);
      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/auth/invite/tok%2F1');
      expect(init.method).toBe('GET');
      expect(init.credentials).toBe('include');
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBeUndefined();

      await expect(client.getInvitationDetails('gone')).rejects.toMatchObject({ status: 404 });

      vi.unstubAllGlobals();
    });

    it('signOutBrowser POSTs the logout path with the CSRF header and does not follow its redirect', async () => {
      const answer = (status: number, type: ResponseType = 'basic') => ({
        ok: status >= 200 && status < 300,
        status,
        type,
        statusText: '',
        headers: new Headers({ 'content-type': 'application/json' }),
        text: async () => '{"error":"refused"}',
        json: async () => ({ error: 'refused' }),
      });
      const fetchMock = vi
        .fn()
        .mockResolvedValueOnce(answer(0, 'opaqueredirect'))
        .mockResolvedValueOnce(answer(303))
        .mockResolvedValueOnce(answer(401))
        .mockResolvedValueOnce(answer(500));
      const client = new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });
      vi.stubGlobal('document', { cookie: '__Host-ah_csrf=csrf-secret-123' });

      // The browser's opaque redirect, a runtime's raw 303, and no session left all resolve.
      await expect(client.signOutBrowser()).resolves.toBeUndefined();
      await expect(client.signOutBrowser()).resolves.toBeUndefined();
      await expect(client.signOutBrowser()).resolves.toBeUndefined();
      const [url, init] = fetchMock.mock.calls[0]!;
      expect(url).toBe('http://example.test/api/v1/auth/logout');
      expect(init.method).toBe('POST');
      expect(init.redirect).toBe('manual');
      expect(init.credentials).toBe('include');
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('csrf-secret-123');

      // A server error is not a sign-out.
      await expect(client.signOutBrowser()).rejects.toMatchObject({ status: 500 });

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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBeUndefined();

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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('onboard-csrf');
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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('invite-csrf');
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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBeUndefined();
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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('role-csrf');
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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('remove-csrf');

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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('send-csrf');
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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('revoke-csrf');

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
      expect((init.headers as Record<string, string>)['X-CSRF-Token']).toBe('executor-csrf');
      expect(JSON.parse(init.body as string)).toEqual({
        executor_id: 'workstation',
        expires_in_seconds: 600,
      });
      expect(result).toEqual(response);

      vi.unstubAllGlobals();
    });
  });
});

describe('ApiClient account limits', () => {
  afterEach(() => {
    TestEventSource.instances = [];
    if (originalEventSource) {
      globalThis.EventSource = originalEventSource;
    } else {
      Reflect.deleteProperty(globalThis, 'EventSource');
    }
    vi.restoreAllMocks();
  });

  function jsonFetch(body: unknown) {
    return vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () => JSON.stringify(body),
    });
  }

  it('lists account limits with the REST query names and encodes an account id', async () => {
    const fetchMock = jsonFetch({ now_ms: 1, accounts: [] });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const list = await client.listAccountLimits({
      provider: 'anthropic',
      agent: 'claude',
      sort: 'provider',
      changed_since: 0,
    });
    expect(list).toEqual({ now_ms: 1, accounts: [] });
    await client.listAccountLimits();
    await client.getAccountLimits('claude:work-a');

    const urls = fetchMock.mock.calls.map(([url]) => url);
    const log = writeTestLog('account-limits-urls', urls.join('\n'));
    expect(urls, testLogHint(log)).toEqual([
      'http://example.test/api/v1/account-limits?provider=anthropic&agent=claude&sort=provider&changed_since=0',
      'http://example.test/api/v1/account-limits',
      'http://example.test/api/v1/account-limits/claude%3Awork-a',
    ]);
  });

  it('reads the account picker items with the REST query names', async () => {
    const items = { agent: 'claude', pinned: false, strategies: [], accounts: [] };
    const fetchMock = jsonFetch(items);
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    expect(await client.getAccountPicker({ agent: 'claude' })).toEqual(items);
    await client.getAccountPicker({
      agent: 'codex',
      sessionId: 'sess 1',
      repo: 'https://github.com/example/repo.git',
    });

    const urls = fetchMock.mock.calls.map(([url]) => url);
    expect(urls).toEqual([
      'http://example.test/api/v1/account-picker?agent=claude',
      'http://example.test/api/v1/account-picker?agent=codex&sessionId=sess+1&repo=https%3A%2F%2Fgithub.com%2Fexample%2Frepo.git',
    ]);
  });

  it('reads one window history with the REST query names (AL18)', async () => {
    const history = {
      now_ms: 5,
      account_id: 'claude:work-a',
      window_kind: 'weekly',
      scope: '',
      limit: 2,
      truncated: true,
      rows: [],
    };
    const fetchMock = jsonFetch(history);
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    expect(
      await client.getAccountLimitHistory('claude:work-a', {
        window_kind: 'weekly',
        scope: 'opus',
        since_ms: 1,
        until_ms: 9,
        before_observation_id: '01JAAAAAAAAAAAAAAAAAAAAAAA',
        limit: 2,
      }),
    ).toEqual(history);
    await client.getAccountLimitHistory('claude:work-a', { window_kind: 'rolling_5h' });

    const urls = fetchMock.mock.calls.map(([url]) => url);
    const log = writeTestLog('account-limit-history-urls', urls.join('\n'));
    expect(urls, testLogHint(log)).toEqual([
      'http://example.test/api/v1/account-limits/claude%3Awork-a/history?window_kind=weekly&scope=opus&since_ms=1&until_ms=9&before_observation_id=01JAAAAAAAAAAAAAAAAAAAAAAA&limit=2',
      'http://example.test/api/v1/account-limits/claude%3Awork-a/history?window_kind=rolling_5h',
    ]);
  });

  it('posts a manual refresh with the WebUI header and returns accepted or refused', async () => {
    const replies = [
      { status: 202, body: { refresh_id: 'r-1', accounts: ['claude:work-a'] } },
      { status: 409, body: { reason: 'backoff', until_ms: 1_800_000_300_000 } },
      { status: 202, body: { refresh_id: 'r-2', accounts: [], skipped: [] } },
    ];
    const fetchMock = vi.fn().mockImplementation(async () => {
      const reply = replies.shift();
      return {
        ok: reply!.status < 300,
        status: reply!.status,
        headers: new Headers({ 'content-type': 'application/json' }),
        text: async () => JSON.stringify(reply!.body),
      };
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const accepted = await client.refreshAccountLimits('claude:work-a');
    const refused = await client.refreshAccountLimits('claude:work-a');
    const all = await client.refreshAccountLimits(undefined, {
      collectors: ['anthropic.oauth_usage'],
    });

    expect(accepted).toEqual({
      status: 'accepted',
      accepted: { refresh_id: 'r-1', accounts: ['claude:work-a'] },
    });
    expect(refused).toEqual({
      status: 'refused',
      refused: { reason: 'backoff', until_ms: 1_800_000_300_000 },
    });
    expect(all.status).toBe('accepted');
    const calls = fetchMock.mock.calls.map(([url, init]) => ({
      url,
      method: (init as RequestInit).method,
      requestedWith: new Headers((init as RequestInit).headers).get('x-ah-requested-with'),
      body: (init as RequestInit).body,
    }));
    const log = writeTestLog('account-limits-refresh', JSON.stringify(calls, null, 2));
    expect(calls, testLogHint(log)).toEqual([
      {
        url: 'http://example.test/api/v1/account-limits/claude%3Awork-a/refresh',
        method: 'POST',
        requestedWith: 'webui',
        body: '{}',
      },
      {
        url: 'http://example.test/api/v1/account-limits/claude%3Awork-a/refresh',
        method: 'POST',
        requestedWith: 'webui',
        body: '{}',
      },
      {
        url: 'http://example.test/api/v1/account-limits/refresh',
        method: 'POST',
        requestedWith: 'webui',
        body: '{"collectors":["anthropic.oauth_usage"]}',
      },
    ]);
  });

  it('subscribes to the account limits events and parses their data', () => {
    globalThis.EventSource = TestEventSource as unknown as typeof EventSource;
    const client = new ApiClient({ baseUrl: 'http://example.test/api/v1' });
    const received: unknown[] = [];

    client.subscribeAccountLimits(event => received.push(event), { provider: 'openai-chatgpt' });

    const source = TestEventSource.instances[0];
    expect(source?.url).toBe(
      'http://example.test/api/v1/account-limits/events?provider=openai-chatgpt',
    );
    const handlers = new Map(
      (source?.addEventListener.mock.calls ?? []).map(
        ([type, handler]) => [type, handler] as [string, (event: MessageEvent<string>) => void],
      ),
    );
    expect([...handlers.keys()]).toEqual([
      'snapshot',
      'window_updated',
      'credentials_updated',
      'refresh_started',
      'refresh_finished',
      'refresh_recorded',
      'sync_status',
      'device_status_updated',
      'view',
      'refresh_pushed',
    ]);

    handlers.get('snapshot')?.({ data: '{"now_ms":5,"accounts":[]}' } as MessageEvent<string>);
    handlers.get('window_updated')?.({
      data: '{"account_id":"codex:work-b","now_ms":6}',
    } as MessageEvent<string>);
    // AL41: the hub view's events reach the page too.
    handlers.get('view')?.({
      data: '{"origin":"local_fallback","hub":"hub-a","as_of_ms":4,"reason":"unreachable","scope":"fleet"}',
    } as MessageEvent<string>);
    handlers.get('device_status_updated')?.({
      data: '{"device_id":"device-b","accounts":["codex:work-b"],"now_ms":7}',
    } as MessageEvent<string>);
    handlers.get('refresh_pushed')?.({
      data: '{"refresh_id":"r-1","account_id":"codex:work-b","acked":true,"now_ms":8}',
    } as MessageEvent<string>);
    expect(received).toEqual([
      { type: 'snapshot', data: { now_ms: 5, accounts: [] } },
      { type: 'window_updated', data: { account_id: 'codex:work-b', now_ms: 6 } },
      {
        type: 'view',
        data: {
          origin: 'local_fallback',
          hub: 'hub-a',
          as_of_ms: 4,
          reason: 'unreachable',
          scope: 'fleet',
        },
      },
      {
        type: 'device_status_updated',
        data: { device_id: 'device-b', accounts: ['codex:work-b'], now_ms: 7 },
      },
      {
        type: 'refresh_pushed',
        data: { refresh_id: 'r-1', account_id: 'codex:work-b', acked: true, now_ms: 8 },
      },
    ]);
  });
});

// Spend-Circuit-Breakers M5 (specs/Spend-Circuit-Breakers.md § "Authority Check
// and Audit Trail"): the two approve-budget routes, and the refusal body the
// WebUI reads its message from. The fetch is a stub because these tests pin
// the client's request shape and body parsing alone; the server side of both
// routes runs for real in the ah-rest-server and WebUI e2e tests.
describe('ApiClient budget approval', () => {
  function client(response: { ok: boolean; status: number; body: unknown }) {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: response.ok,
      status: response.status,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () => JSON.stringify(response.body),
    });
    return {
      fetchMock,
      api: new ApiClient({
        baseUrl: 'http://example.test/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      }),
    };
  }

  it('posts the top-up to the session and the task routes', async () => {
    const answer = {
      overrideId: 'o-1',
      scope: 'campaign',
      window: 'per_campaign',
      unit: 'usd',
      delta: 10_000_000,
      newLimit: 20_000_000,
      spent: 10_040_000,
      approvedBy: 'owner',
      resumed: [{ sessionId: 's/1', status: 'running', woken: true }],
    };
    const { fetchMock, api } = client({ ok: true, status: 200, body: answer });
    const request = { unit: 'usd' as const, mode: 'add' as const, amount: 10_000_000 };
    await expect(api.approveSessionBudget('s/1', request)).resolves.toEqual(answer);
    await api.approveTaskBudget(
      'task-1',
      { ...request, reason: 'one more round' },
      { tenantId: 'org-a', projectId: 'p-1' },
    );
    const [sessionUrl, sessionInit] = fetchMock.mock.calls[0] ?? [];
    expect(sessionUrl).toBe('http://example.test/api/v1/sessions/s%2F1/approve-budget');
    expect(sessionInit?.method).toBe('POST');
    expect(JSON.parse(String(sessionInit?.body))).toEqual(request);
    const [taskUrl, taskInit] = fetchMock.mock.calls[1] ?? [];
    expect(taskUrl).toBe(
      'http://example.test/api/v1/tasks/task-1/approve-budget?org_id=org-a&project_id=p-1',
    );
    expect(JSON.parse(String(taskInit?.body))).toEqual({ ...request, reason: 'one more round' });
  });

  it('reads the refusal code, detail and next approver', async () => {
    const { api } = client({
      ok: false,
      status: 403,
      body: {
        error: 'spend_envelope_exceeded',
        detail: 'lead approved $25.00 of a $30.00 monthly envelope',
        nextApprover: { role: 'product-owner', people: ['maria', 7] },
      },
    });
    const error = await api
      .approveSessionBudget('s-1', { unit: 'usd', mode: 'add', amount: 50_000_000 })
      .catch((caught: unknown) => caught);
    expect(readSpendApprovalRefusal(error)).toEqual({
      status: 403,
      code: 'spend_envelope_exceeded',
      detail: 'lead approved $25.00 of a $30.00 monthly envelope',
      nextApprover: { role: 'product-owner', people: ['maria'] },
    });
    expect(readSpendApprovalRefusal(new Error('offline'))).toEqual({ status: 0 });
  });

  // Round D's test, updated for round D2: the `branch` gap it dropped as
  // malformed is now a level (the session's own ceiling), so it is kept, and
  // an unknown level stands in for it; the request carries an absolute
  // top-up too.
  it('sends explicit level top-ups and reads the gaps of a refusal', async () => {
    const { fetchMock, api } = client({
      ok: false,
      status: 409,
      body: {
        error: 'spend_ancestor_top_up_required',
        detail: 'campaign needs at least +$2.05, org needs at least +$0.05',
        topUpGaps: [
          { level: 'campaign', unit: 'usd', minimum: 2_040_001 },
          { level: 'org', unit: 'usd', minimum: 40_001 },
          { level: 'branch', unit: 'usd', minimum: 1 },
          { level: 'planet', unit: 'usd', minimum: 1 },
          { level: 'org', unit: 'eur', minimum: 1 },
          { level: 'role', unit: 'tokens', minimum: -3 },
        ],
      },
    });
    const request = {
      unit: 'usd' as const,
      mode: 'add' as const,
      amount: 5_000_000,
      topUps: [
        { level: 'campaign' as const, unit: 'usd' as const, amount: 1_000_000 },
        { level: 'org' as const, unit: 'usd' as const, mode: 'set' as const, amount: 12_000_000 },
      ],
    };
    const error = await api.approveSessionBudget('s-1', request).catch((caught: unknown) => caught);
    const [, init] = fetchMock.mock.calls[0] ?? [];
    expect(JSON.parse(String(init?.body))).toEqual(request);
    expect(readSpendApprovalRefusal(error)).toEqual({
      status: 409,
      code: 'spend_ancestor_top_up_required',
      detail: 'campaign needs at least +$2.05, org needs at least +$0.05',
      topUpGaps: [
        { level: 'campaign', unit: 'usd', minimum: 2_040_001 },
        { level: 'org', unit: 'usd', minimum: 40_001 },
        { level: 'branch', unit: 'usd', minimum: 1 },
      ],
    });
  });
});

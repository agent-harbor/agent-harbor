/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient } from './client.js';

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

    it('signinBrowser sends clientType:"browser", credentials:include, and returns only the user (no bearer)', async () => {
      const fetchMock = vi.fn().mockResolvedValue(
        okJson({ user: { id: 'u-1', email: 'a@b.co', name: 'A' } }),
      );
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
  });
});

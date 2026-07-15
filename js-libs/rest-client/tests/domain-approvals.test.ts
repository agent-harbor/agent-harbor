/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Tests for the EG1 egress (domain) broker approval REST client wrappers
 * (`listDomainApprovals` / `resolveDomainApproval`). Mirrors the broker REST
 * contract in `crates/ah-rest-api-contract/src/domain.rs`. Unlike the sudo
 * wrappers, a domain decision carries NO credential.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  DomainApproval,
  DomainApprovalListResponse,
  ResolveDomainApprovalResponse,
} from '../src/types.js';

describe('test_rest_client_domain_approval_wrappers', () => {
  it('lists pending domain approvals and posts an allow-persist decision', async () => {
    const approval: DomainApproval = {
      id: 7,
      sessionId: 'session-1',
      requester: { uid: 1000, gid: 1000 },
      host: 'api.example.com',
      reason: 'fetch the SDK',
      cwd: '/tmp',
    };
    const listResponse: DomainApprovalListResponse = { items: [approval] };
    const resolved: ResolveDomainApprovalResponse = { id: 7, resolved: true };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();

      if (url.endsWith('/sessions/session-1/domain-approvals') && init?.method === undefined) {
        return new Response(JSON.stringify(listResponse), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (
        url.endsWith('/sessions/session-1/domain-approvals/7/decision') &&
        init?.method === 'POST'
      ) {
        // A domain decision carries no credential.
        const body = JSON.parse(String(init.body));
        expect(body).toEqual({ decision: { action: 'allow-persist', scope: 'session' } });
        expect('credential' in body).toBe(false);
        return new Response(JSON.stringify(resolved), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      throw new Error(`unexpected REST client request: ${url}`);
    });

    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(client.listDomainApprovals('session-1')).resolves.toEqual(listResponse);
    await expect(
      client.resolveDomainApproval('session-1', 7, {
        decision: { action: 'allow-persist', scope: 'session' },
      }),
    ).resolves.toEqual(resolved);
  });

  it('posts a deny decision without a credential', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (
        url.endsWith('/sessions/session-2/domain-approvals/3/decision') &&
        init?.method === 'POST'
      ) {
        const body = JSON.parse(String(init.body));
        expect(body).toEqual({ decision: { action: 'deny' } });
        expect('credential' in body).toBe(false);
        return new Response(JSON.stringify({ id: 3, resolved: true }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      throw new Error(`unexpected REST client request: ${url}`);
    });

    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.resolveDomainApproval('session-2', 3, { decision: { action: 'deny' } }),
    ).resolves.toEqual({ id: 3, resolved: true });
  });
});

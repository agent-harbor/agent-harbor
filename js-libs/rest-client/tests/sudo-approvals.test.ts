/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Tests for the M5/M6 sudo-broker approval REST client wrappers
 * (`listSudoApprovals` / `resolveSudoApproval`). Mirrors the broker REST
 * contract in `crates/ah-rest-api-contract/src/sudo.rs`.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ResolveSudoApprovalResponse,
  SudoApproval,
  SudoApprovalListResponse,
} from '../src/types.js';

describe('test_rest_client_sudo_approval_wrappers', () => {
  it('lists pending sudo approvals and posts allow/deny decisions with optional credential', async () => {
    const approval: SudoApproval = {
      id: 7,
      sessionId: 'session-1',
      requester: { uid: 1000, gid: 1000 },
      command: 'systemctl restart docker',
      reason: 'docker is dead',
      cwd: '/tmp',
      runAs: 'root',
      armed: false,
    };
    const listResponse: SudoApprovalListResponse = { items: [approval] };
    const resolved: ResolveSudoApprovalResponse = { id: 7, resolved: true };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();

      if (url.endsWith('/sessions/session-1/sudo-approvals') && init?.method === undefined) {
        return new Response(JSON.stringify(listResponse), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (
        url.endsWith('/sessions/session-1/sudo-approvals/7/decision') &&
        init?.method === 'POST'
      ) {
        // The credential rides out-of-band of the decision and is only present
        // when the broker is unarmed and the action is an approval.
        expect(JSON.parse(String(init.body))).toEqual({
          decision: { action: 'allow' },
          credential: 'hunter2',
        });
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

    await expect(client.listSudoApprovals('session-1')).resolves.toEqual(listResponse);
    await expect(
      client.resolveSudoApproval('session-1', 7, {
        decision: { action: 'allow' },
        credential: 'hunter2',
      }),
    ).resolves.toEqual(resolved);
  });

  it('posts a deny decision without a credential', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (
        url.endsWith('/sessions/session-2/sudo-approvals/3/decision') &&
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
      client.resolveSudoApproval('session-2', 3, { decision: { action: 'deny' } }),
    ).resolves.toEqual({ id: 3, resolved: true });
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Contract tests for the approval-request REST client wrappers
 * (`listApprovalRequests` / `decideApprovalRequest` / `withdrawApprovalRequest`).
 *
 * The routes are those registered in `crates/ah-rest-server/src/server.rs`
 * (`/approval-requests`, `/:id/decision`, `/:id/withdraw`); the shapes are the
 * schemas of `public-repo/api/openapi.json` generated from
 * `crates/ah-rest-api-contract/src/approvals.rs`. The first group checks the
 * request line (method, path, query, body) the client sends; the second checks
 * fully populated documents typed with the client's own types against the
 * generated schemas in both directions, so a renamed, misspelled or missing
 * field on either side fails here rather than against a live server.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ApprovalDecisionRequest,
  ApprovalRequest,
  ApprovalRequestListResponse,
} from '../src/types.js';

interface Recorded {
  url: string;
  method: string;
  body: unknown;
}

function clientRecording(response: unknown): { client: ApiClient; calls: Recorded[] } {
  const calls: Recorded[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({
      url: typeof input === 'string' ? input : input.toString(),
      method: init?.method ?? 'GET',
      body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
    });
    return new Response(JSON.stringify(response), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  const client = new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as typeof fetch,
  });
  return { client, calls };
}

const FULL_REQUEST: ApprovalRequest = {
  id: '7',
  status: 'pending',
  category: 'publication.approve',
  step: {
    kind: 'message',
    summary: 'Send an enquiry',
    counterparty: 'counterparty-a@example.test',
    template: 'enquiry',
    templateFields: { item: 'item-1' },
    renderedFromTemplate: true,
    text: 'Hello?',
    details: [{ label: 'term', value: 'x' }],
    site: 'market.example.test',
    amountMinor: 1250,
    currency: 'USD',
  },
  evidence: [{ kind: 'thread', label: 'Thread', reference: 'ref-1', excerpt: 'excerpt' }],
  taskId: 'task-1',
  sessionId: 'session-1',
  requestedBy: 'agent-1',
  surface: {
    url: 'https://checkout.example.test/pay',
    completion: { kind: 'page_url_starts_with', url: 'https://checkout.example.test/done' },
    paymentMethod: 'virtual-card-1',
  },
  createdAt: '2026-11-13T10:00:00.000Z',
  completedAt: '2026-11-13T10:05:00.000Z',
  expiresAt: '2026-11-14T10:00:00.000Z',
  decision: {
    outcome: 'approved',
    decidedBy: 'person-1',
    decidedAt: '2026-11-13T10:05:00.000Z',
    approvedText: 'Hello?',
    edited: false,
    reason: 'fine',
    kind: 'policy',
    subject: 'policy:policy-1@3',
    policy: {
      scope: 'workspace',
      workspace: 'ws-1',
      revision: 3,
      key: 'message.send',
      context: 'session',
      effect: 'unattended',
    },
  },
  coveredBy: 'grant-1',
  alsoCoveredBy: ['grant-2'],
  pendingGrant: {
    grantId: 'grant-1',
    capability: 'message.send',
    runsAt: '2026-11-13T10:10:00.000Z',
    alsoGrantIds: ['grant-2'],
  },
  pendingPolicy: {
    policyId: 'policy-1',
    settlement: {
      scope: 'workspace',
      workspace: 'ws-1',
      revision: 3,
      key: 'message.send',
      context: 'session',
      effect: 'unattended',
    },
    capabilities: ['message.send'],
    uses: ['message.send'],
    runsAt: '2026-11-13T10:10:00.000Z',
  },
  settledBy: 'policy:policy-1@3',
  policyRevision: 3,
  audit: [
    {
      at: '2026-11-13T10:00:00.000Z',
      event: 'raised',
      actor: 'agent-1',
      actorKind: 'agent',
      grant: 'publication.approve',
      detail: 'd',
      policyChange: {
        credential: 'ui-token',
        revisionBefore: 2,
        revisionAfter: 3,
        presetBefore: 'standard',
        presetAfter: 'standard',
        entries: [{ key: 'message.send', before: 'approval', after: 'unattended' }],
        fields: ['ceiling'],
        effective: [
          {
            capability: 'message.send',
            tier: 'write_gated',
            context: 'session',
            before: 'approval',
            after: 'unattended',
          },
        ],
      },
    },
  ],
  links: { self: '/a', decision: '/b', withdraw: '/c' },
};

const FULL_DECISION: ApprovalDecisionRequest = {
  decision: 'approve',
  editedText: 'edited',
  reason: 'why',
};

describe('test_rest_client_approval_request_wrappers', () => {
  it('lists with the status and sessionId query the server reads', async () => {
    const list: ApprovalRequestListResponse = { items: [FULL_REQUEST], total: 1 };
    const { client, calls } = clientRecording(list);
    await expect(client.listApprovalRequests('pending', 'session-1')).resolves.toEqual(list);
    await client.listApprovalRequests();
    expect(calls[0]).toMatchObject({
      url: 'http://localhost:8080/api/v1/approval-requests?status=pending&sessionId=session-1',
      method: 'GET',
    });
    expect(calls[1]).toMatchObject({
      url: 'http://localhost:8080/api/v1/approval-requests',
      method: 'GET',
    });
  });

  it('posts a decision to /approval-requests/{id}/decision with camelCase fields', async () => {
    const { client, calls } = clientRecording(FULL_REQUEST);
    await client.decideApprovalRequest('7', FULL_DECISION);
    expect(calls[0]).toEqual({
      url: 'http://localhost:8080/api/v1/approval-requests/7/decision',
      method: 'POST',
      body: { decision: 'approve', editedText: 'edited', reason: 'why' },
    });
  });

  it('posts a withdrawal to /approval-requests/{id}/withdraw, with the reason only when given', async () => {
    const { client, calls } = clientRecording(FULL_REQUEST);
    await client.withdrawApprovalRequest('7');
    await client.withdrawApprovalRequest('7', 'changed my mind');
    expect(calls[0]).toEqual({
      url: 'http://localhost:8080/api/v1/approval-requests/7/withdraw',
      method: 'POST',
      body: {},
    });
    expect(calls[1]?.body).toEqual({ reason: 'changed my mind' });
  });
});

describe('test_rest_client_approval_types_match_openapi', () => {
  type Schema = {
    properties?: Record<string, unknown>;
    required?: string[];
  };
  const spec = JSON.parse(
    readFileSync(
      fileURLToPath(new URL('../../../public-repo/api/openapi.json', import.meta.url)),
      'utf8',
    ),
  ) as { components: { schemas: Record<string, Schema> } };

  /** The fixture's keys equal the schema's properties and cover its required ones. */
  function expectKeysMatch(schemaName: string, value: object): void {
    const schema = spec.components.schemas[schemaName];
    expect(schema, `schema ${schemaName} is in openapi.json`).toBeDefined();
    const properties = Object.keys(schema?.properties ?? {}).sort();
    expect(Object.keys(value).sort(), schemaName).toEqual(properties);
    for (const required of schema?.required ?? []) {
      expect(Object.keys(value), `${schemaName}.${required} is required`).toContain(required);
    }
  }

  it('matches the generated schemas field for field', () => {
    expectKeysMatch('ApprovalRequest', FULL_REQUEST);
    expectKeysMatch('ApprovalStep', FULL_REQUEST.step);
    expectKeysMatch('ApprovalDetail', FULL_REQUEST.step.details![0]!);
    expectKeysMatch('ApprovalEvidence', FULL_REQUEST.evidence![0]!);
    expectKeysMatch('ApprovalDecisionRecord', FULL_REQUEST.decision!);
    expectKeysMatch('PendingGrant', FULL_REQUEST.pendingGrant!);
    expectKeysMatch('PendingPolicy', FULL_REQUEST.pendingPolicy!);
    expectKeysMatch('PolicySettlement', FULL_REQUEST.pendingPolicy!.settlement);
    expectKeysMatch('ApprovalAuditEntry', FULL_REQUEST.audit[0]!);
    expectKeysMatch('PolicyChangeRecord', FULL_REQUEST.audit[0]!.policyChange!);
    expectKeysMatch('PolicyEntryChange', FULL_REQUEST.audit[0]!.policyChange!.entries[0]!);
    expectKeysMatch('EffectChange', FULL_REQUEST.audit[0]!.policyChange!.effective[0]!);
    expectKeysMatch('ApprovalSurface', FULL_REQUEST.surface!);
    expectKeysMatch('ApprovalRequestLinks', FULL_REQUEST.links);
    expectKeysMatch('ApprovalDecisionRequest', FULL_DECISION);
    expectKeysMatch('ApprovalRequestList', { items: [], total: 0 });
  });

  it('spells the enumerations as the server does', () => {
    const schemas = spec.components.schemas as Record<string, { enum?: string[] }>;
    expect(schemas.ApprovalStepKind?.enum).toEqual([
      'message',
      'offer',
      'transfer',
      'payment',
      'contract',
      'captcha',
      'site_pack',
      'site_pack_promotion',
      'site_pack_publication',
      'setup_plan',
    ]);
    expect(schemas.ApprovalVerdict?.enum).toEqual(['approve', 'reject']);
    expect(schemas.ApprovalOutcome?.enum).toEqual(['approved', 'rejected']);
    expect(schemas.ApprovalActorKind?.enum).toEqual(['person', 'agent', 'system']);
    expect(schemas.LoginStatus?.enum).toEqual(['pending', 'completed', 'expired', 'withdrawn']);
  });
});

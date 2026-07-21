/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Tests for the Session-Sharing M9 moderated-driving (suggest-and-approve) REST
 * client wrappers (`listSuggestions` / `submitSuggestion` / `approveSuggestion` /
 * `dismissSuggestion`). Mirrors the REST surface in
 * `crates/ah-rest-server/src/handlers/suggestions.rs` and the contract types in
 * `crates/ah-rest-api-contract/src/suggestions.rs`.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ListSuggestionsResponse,
  ResolveSuggestionResponse,
  Suggestion,
  SubmitSuggestionResponse,
} from '../src/types.js';

function suggestion(overrides: Partial<Suggestion> = {}): Suggestion {
  return {
    id: 'sug-1',
    sessionId: 'session-1',
    suggesterId: 'user-42',
    suggesterKind: 'collaborator',
    suggesterDisplay: 'Grace Hopper',
    body: 'Please run the migration',
    status: 'pending',
    createdAt: 1_700_000_000,
    ...overrides,
  };
}

describe('test_rest_client_suggestion_wrappers', () => {
  it('lists the pending approval queue', async () => {
    const listResponse: ListSuggestionsResponse = { suggestions: [suggestion()] };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/sessions/session-1/suggestions') && init?.method === undefined) {
        return new Response(JSON.stringify(listResponse), {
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

    await expect(client.listSuggestions('session-1')).resolves.toEqual(listResponse);
  });

  it('submits a proposal via POST with the input body', async () => {
    const created: SubmitSuggestionResponse = {
      suggestion: suggestion({ id: 'sug-9' }),
      autoApproved: false,
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/sessions/session-1/suggestions') && init?.method === 'POST') {
        expect(JSON.parse(String(init.body))).toEqual({
          input: 'Try the other branch',
          category: 'task.steer',
        });
        return new Response(JSON.stringify(created), {
          status: 201,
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
      client.submitSuggestion('session-1', {
        input: 'Try the other branch',
        category: 'task.steer',
      }),
    ).resolves.toEqual(created);
  });

  it('approves a proposal (verbatim) with no edited body', async () => {
    const resolved: ResolveSuggestionResponse = {
      suggestion: suggestion({ id: 'sug-3', status: 'approved', decidedBy: 'owner' }),
      delivered: true,
      attribution: '[from: Grace Hopper (suggested), approved by owner]',
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (
        url.endsWith('/sessions/session-1/suggestions/sug-3/approve') &&
        init?.method === 'POST'
      ) {
        // A verbatim approve carries an empty body (no editedBody key).
        const body = JSON.parse(String(init.body));
        expect(body).toEqual({});
        expect('editedBody' in body).toBe(false);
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

    await expect(client.approveSuggestion('session-1', 'sug-3')).resolves.toEqual(resolved);
  });

  it('edit-and-approve sends editedBody and the approver name header', async () => {
    const resolved: ResolveSuggestionResponse = {
      suggestion: suggestion({
        id: 'sug-5',
        status: 'approved',
        editedBody: 'Run the migration in a dry run first',
        decidedBy: 'Ada',
      }),
      delivered: true,
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (
        url.endsWith('/sessions/session-1/suggestions/sug-5/approve') &&
        init?.method === 'POST'
      ) {
        expect(JSON.parse(String(init.body))).toEqual({
          editedBody: 'Run the migration in a dry run first',
        });
        const headers = new Headers(init.headers);
        expect(headers.get('x-ah-approver-name')).toBe('Ada');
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

    await expect(
      client.approveSuggestion('session-1', 'sug-5', {
        editedBody: 'Run the migration in a dry run first',
        approverName: 'Ada',
      }),
    ).resolves.toEqual(resolved);
  });

  it('dismisses a proposal with an optional reason', async () => {
    const resolved: ResolveSuggestionResponse = {
      suggestion: suggestion({
        id: 'sug-7',
        status: 'dismissed',
        reason: 'out of scope',
        decidedBy: 'owner',
      }),
      delivered: false,
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (
        url.endsWith('/sessions/session-1/suggestions/sug-7/dismiss') &&
        init?.method === 'POST'
      ) {
        expect(JSON.parse(String(init.body))).toEqual({ reason: 'out of scope' });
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

    await expect(
      client.dismissSuggestion('session-1', 'sug-7', { reason: 'out of scope' }),
    ).resolves.toEqual(resolved);
  });
});

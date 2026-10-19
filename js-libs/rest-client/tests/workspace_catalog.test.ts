/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * WA1 — the workspace catalog's deletion and the DB workspace configuration
 * layer round-trip through the REST client: `DELETE /api/v1/workspaces/{id}`,
 * `GET /api/v1/workspaces/{id}/configuration` and
 * `GET /api/v1/sessions/{id}/configuration` are addressed by the workspace's
 * `ws_<ULID>` identity (or the session id) and decode the contract shapes.
 *
 * Mocks: `fetch` is stubbed because this suite checks only the client's
 * request addressing and response decoding; the server side of these
 * endpoints runs for real in `e2e_wa1_catalog_api_delete` and
 * `e2e_wa1_db_workspace_scope_reaches_sessions`
 * (crates/ah-cli/tests/wa1_workspace_catalog_e2e.rs).
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  CatalogWorkspace,
  SessionConfiguration,
  WorkspaceConfiguration,
} from '../src/types.js';

const ID = 'ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6';

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

function makeClient(fetchMock: ReturnType<typeof vi.fn>): ApiClient {
  return new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as unknown as typeof fetch,
  });
}

const workspace: CatalogWorkspace = {
  id: ID,
  name: 'alpha',
  teamId: 'team-1',
  createdAt: '2026-10-12T00:00:00Z',
  enrollment: { state: 'enrolled', source: { kind: 'db-only' } },
};

describe('workspace catalog deletion and configuration', () => {
  it('deletes a workspace by identity', async () => {
    const fetchMock = vi.fn(async () => jsonResponse(workspace));
    const response = await makeClient(fetchMock).deleteWorkspace(ID);
    expect(response).toEqual(workspace);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe(`http://localhost:8080/api/v1/workspaces/${ID}`);
    expect((init as RequestInit).method).toBe('DELETE');
  });

  it('reads a workspace and its DB workspace layer', async () => {
    const body: WorkspaceConfiguration = {
      workspace,
      fragments: [
        {
          fragmentName: 'extensions',
          document: { extensions: { probe: { enabled: true } } },
          enforced: [],
        },
      ],
    };
    const fetchMock = vi.fn(async () => jsonResponse(body));
    const response = await makeClient(fetchMock).getWorkspaceConfiguration(ID);
    expect(response).toEqual(body);
    const [url] = fetchMock.mock.calls[0]!;
    expect(url).toBe(`http://localhost:8080/api/v1/workspaces/${ID}/configuration`);
  });

  it("reads a session's resolved database configuration", async () => {
    const body: SessionConfiguration = {
      sessionId: 'session-1',
      teamId: 'team-1',
      workspaceId: ID,
      document: { extensions: { probe: { enabled: true } } },
      origins: { 'extensions.probe.enabled': 'db-workspace' },
      fragments: { 'extensions.probe.enabled': 'extensions' },
    };
    const fetchMock = vi.fn(async () => jsonResponse(body));
    const response = await makeClient(fetchMock).getSessionConfiguration('session-1');
    expect(response).toEqual(body);
    const [url] = fetchMock.mock.calls[0]!;
    expect(url).toBe('http://localhost:8080/api/v1/sessions/session-1/configuration');
  });
});

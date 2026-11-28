/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * EX17 — the per-scope default editors (`GET/PUT /api/v1/extensions/defaults`) and
 * the general config reload (`POST /api/v1/config/reload`, marketplace subsystem)
 * round-trip through the REST client: reading a scope's enabled set + effective
 * union, writing add/remove with structured option overrides at a scope, and
 * reloading the offered catalog with its diff + disabled transitions.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ExtensionDefaultsResponse,
  SetExtensionDefaultsRequest,
  ConfigReloadResponse,
} from '../src/types.js';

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

describe('verify_extensions_defaults_and_reload_round_trip', () => {
  it('reads a scope enabled set + effective union with a workspaceId selector', async () => {
    const body: ExtensionDefaultsResponse = {
      scope: 'workspace',
      workspaceId: 'ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6',
      enabled: [
        { name: 'figma-wireframing', state: 'enabled', options: { project: 'storefront' } },
        {
          name: 'legacy-linter',
          state: 'disabled',
          disabledReason: 'removed-from-catalog',
          remediation: 'install repo-stats',
        },
      ],
      effective: [{ name: 'figma-wireframing', state: 'enabled' }],
    };
    const fetchMock = vi.fn(async () => jsonResponse(body));
    const client = makeClient(fetchMock);

    const response = await client.getExtensionDefaults('workspace', {
      workspaceId: 'ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6',
    });

    expect(response).toEqual(body);
    // A disabled entry is surfaced (never omitted) with its remediation.
    expect(response.enabled[1]?.state).toBe('disabled');
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe(
      'http://localhost:8080/api/v1/extensions/defaults?scope=workspace&workspaceId=ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6',
    );
    expect((init as RequestInit).method).toBeUndefined();
  });

  it('writes add/remove with structured options at a repo scope', async () => {
    const request: SetExtensionDefaultsRequest = {
      scope: 'repo',
      repoId: 42,
      add: [{ name: 'repo-stats', options: { window: '90d' } }],
      remove: ['legacy-linter'],
    };
    const body: ExtensionDefaultsResponse = {
      scope: 'repo',
      repoId: 42,
      enabled: [{ name: 'repo-stats', state: 'enabled', options: { window: '90d' } }],
    };
    const fetchMock = vi.fn(async () => jsonResponse(body));
    const client = makeClient(fetchMock);

    const response = await client.setExtensionDefaults(request);

    expect(response).toEqual(body);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe('http://localhost:8080/api/v1/extensions/defaults');
    expect((init as RequestInit).method).toBe('PUT');
    // The write carries the scope, the structured option override, and the removal.
    expect(JSON.parse((init as RequestInit).body as string)).toEqual(request);
  });

  it('reloads the marketplace subsystem and returns catalog + diff + disabled', async () => {
    const body: ConfigReloadResponse = {
      subsystems: {
        marketplace: {
          catalog: [{ name: 'repo-stats', version: '1.1.0', title: 'Repository Stats' }],
          diff: {
            added: [{ name: 'repo-stats', version: '1.1.0' }],
            removed: [{ name: 'old-metrics', version: '0.9.0' }],
          },
          disabled: [
            {
              name: 'old-metrics',
              reason: 'removed-from-catalog',
              remediation: 'Install the replacement Extension.',
              remediationFile: 'ah-db://acme/old-metrics',
            },
          ],
        },
      },
    };
    const fetchMock = vi.fn(async () => jsonResponse(body));
    const client = makeClient(fetchMock);

    const response = await client.reloadConfig({ subsystems: ['marketplace'] });

    expect(response).toEqual(body);
    expect(response.subsystems.marketplace?.diff?.removed?.[0]?.name).toBe('old-metrics');
    expect(response.subsystems.marketplace?.disabled?.[0]?.remediationFile).toBe(
      'ah-db://acme/old-metrics',
    );
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe('http://localhost:8080/api/v1/config/reload');
    expect((init as RequestInit).method).toBe('POST');
    expect(JSON.parse((init as RequestInit).body as string)).toEqual({
      subsystems: ['marketplace'],
    });
  });

  it('reloads all subsystems when none are named (empty body)', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ subsystems: {} }));
    const client = makeClient(fetchMock);

    await client.reloadConfig();

    const [, init] = fetchMock.mock.calls[0]!;
    expect(JSON.parse((init as RequestInit).body as string)).toEqual({});
  });
});

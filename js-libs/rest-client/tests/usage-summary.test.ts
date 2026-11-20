/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The usage summary calls (specs/REST-Service/API.md § Session Usage Summary,
 * § Session watch streams; milestone M12a of the status-row plan) and the
 * guard that keeps the client's hand-written `SessionUsage*` types equal to the
 * contract.
 *
 * Mocks, justified: the client's `fetch` and the browser's `EventSource` are
 * replaced by recording fakes, because this package is covered without a
 * server or a browser; the server's real behaviour is covered by the Rust
 * suites (`usage_summary`, `usage_summary_stream`) and the WebUI's Playwright
 * spec against the real routes. The drift guard mocks nothing: it parses the
 * real `src/types.ts` with the TypeScript compiler and the real
 * `public-repo/api/openapi.json`, which is generated from
 * `ah-rest-api-contract`.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import * as ts from 'typescript';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

const BASE = 'http://example.test/api/v1';

/** A recording EventSource: tests drive its frames and read what the client did to it. */
class FakeEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];
  readyState = FakeEventSource.OPEN;
  onerror: ((event: unknown) => void) | null = null;
  closed = false;
  private readonly listeners = new Map<string, Array<(event: MessageEvent<string>) => void>>();

  constructor(readonly url: string) {
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: (event: MessageEvent<string>) => void): void {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }

  close(): void {
    this.closed = true;
    this.readyState = FakeEventSource.CLOSED;
  }

  emit(type: string, data: string): void {
    for (const listener of this.listeners.get(type) ?? []) {
      listener({ data } as MessageEvent<string>);
    }
  }
}

afterEach(() => {
  FakeEventSource.instances = [];
  vi.unstubAllGlobals();
});

describe('usage summary calls', () => {
  it('reads the one-shot summary at the session route', async () => {
    const summary = { sessionId: 'ses 1', usageSource: false };
    const fetchMock = vi.fn(
      async () =>
        new Response(JSON.stringify(summary), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
    );
    const client = new ApiClient({ baseUrl: BASE, fetch: fetchMock as unknown as typeof fetch });

    expect(await client.getSessionUsageSummary('ses 1')).toEqual(summary);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      `${BASE}/sessions/ses%201/usage-summary`,
    ]);
  });

  it('names the watch route at each level', () => {
    const client = new ApiClient({ baseUrl: BASE });
    expect(client.getSessionWatchUrl('ses-1', 'card')).toBe(
      `${BASE}/sessions/ses-1/watch?level=card`,
    );
    expect(client.getSessionWatchUrl('ses-1', 'detail')).toBe(
      `${BASE}/sessions/ses-1/watch?level=detail`,
    );
  });

  it('passes each snapshot and change frame whole, and closes nothing', () => {
    vi.stubGlobal('EventSource', FakeEventSource);
    const client = new ApiClient({ baseUrl: BASE });
    const snapshots: unknown[] = [];
    const changes: unknown[] = [];
    const source = client.subscribeToSessionWatch('ses-1', 'card', {
      onSnapshot: frame => snapshots.push(frame),
      onChange: frame => changes.push(frame),
    }) as unknown as FakeEventSource;

    expect(source.url).toBe(`${BASE}/sessions/ses-1/watch?level=card`);
    source.emit(
      'snapshot',
      '{"sessionId":"ses-1","level":"card","status":"running","awaitsInput":false}',
    );
    source.emit(
      'change',
      '{"sessionId":"ses-1","level":"card","status":"completed","awaitsInput":false}',
    );
    // A frame that is not JSON is dropped without stopping the stream.
    const logged = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    source.emit('change', 'not json');
    logged.mockRestore();
    expect(snapshots).toEqual([
      { sessionId: 'ses-1', level: 'card', status: 'running', awaitsInput: false },
    ]);
    expect(changes).toEqual([
      { sessionId: 'ses-1', level: 'card', status: 'completed', awaitsInput: false },
    ]);
    expect(source.closed).toBe(false);
  });

  it('reports a broken connection and whether the browser gave up', () => {
    vi.stubGlobal('EventSource', FakeEventSource);
    const client = new ApiClient({ baseUrl: BASE });
    const errors: boolean[] = [];
    const source = client.subscribeToSessionWatch('ses-1', 'detail', {
      onSnapshot: () => undefined,
      onChange: () => undefined,
      onError: closed => errors.push(closed),
    }) as unknown as FakeEventSource;

    source.readyState = FakeEventSource.CONNECTING;
    source.onerror?.({});
    source.close();
    source.onerror?.({});
    expect(errors).toEqual([false, true]);
  });
});

// ---------------------------------------------------------------------------
// The types equal the contract
// ---------------------------------------------------------------------------

interface SchemaObject {
  properties?: Record<string, unknown>;
  required?: string[];
}

const openapi = JSON.parse(
  readFileSync(fileURLToPath(new URL('../../../public-repo/api/openapi.json', import.meta.url)), {
    encoding: 'utf8',
  }),
) as { components: { schemas: Record<string, SchemaObject> } };

/** `[name, optional]` of each property of the interfaces of `src/types.ts`, by interface name. */
function interfaceFields(): Map<string, Map<string, boolean>> {
  const path = fileURLToPath(new URL('../src/types.ts', import.meta.url));
  const file = ts.createSourceFile(
    path,
    readFileSync(path, { encoding: 'utf8' }),
    ts.ScriptTarget.ES2022,
    true,
  );
  const interfaces = new Map<string, Map<string, boolean>>();
  file.forEachChild(node => {
    if (!ts.isInterfaceDeclaration(node)) return;
    const fields = new Map<string, boolean>();
    for (const member of node.members) {
      if (ts.isPropertySignature(member) && member.name && ts.isIdentifier(member.name)) {
        fields.set(member.name.text, member.questionToken !== undefined);
      }
    }
    interfaces.set(node.name.text, fields);
  });
  return interfaces;
}

/** TypeScript interface of the client, schema of the contract. */
const MIRRORED: Array<[string, string]> = [
  ['SessionUsageSummary', 'SessionUsageSummary'],
  ['SessionUsageCost', 'SessionUsageCost'],
  ['SessionUsageCostRow', 'SessionUsageCostRow'],
  ['SessionUsageCostByKind', 'SessionUsageCostByKind'],
  ['SessionUsageCostByBasis', 'SessionUsageCostByBasis'],
  ['SessionUsageLineage', 'SessionUsageLineage'],
  ['SessionUsageRate', 'SessionUsageRate'],
  ['SessionUsageRateHistory', 'SessionUsageRateHistory'],
  ['SessionUsageContext', 'SessionUsageContext'],
  ['SessionUsageContextWindow', 'SessionUsageContextWindow'],
  ['SessionUsageCompaction', 'SessionUsageCompaction'],
];

describe('the client types equal ah-rest-api-contract (openapi.json)', () => {
  const interfaces = interfaceFields();

  it.each(MIRRORED)('%s has the contract schema %s fields and optionality', (name, schemaName) => {
    const fields = interfaces.get(name);
    const schema = openapi.components.schemas[schemaName];
    // Vacuity guards: both sides exist and are not empty.
    expect(fields, `interface ${name} in src/types.ts`).toBeDefined();
    expect(schema, `schema ${schemaName} in openapi.json`).toBeDefined();
    const wire = Object.keys(schema!.properties ?? {}).sort();
    expect(wire.length).toBeGreaterThan(0);

    expect([...fields!.keys()].sort()).toEqual(wire);
    const required = new Set(schema!.required ?? []);
    const optionalInClient = [...fields!].filter(([, optional]) => optional).map(([key]) => key);
    const optionalOnWire = wire.filter(key => !required.has(key));
    expect(optionalInClient.sort()).toEqual(optionalOnWire);
  });

  it('would fail if a field were added on one side only (negative control)', () => {
    const fields = new Map(interfaces.get('SessionUsageRate'));
    fields.set('invented', false);
    const wire = Object.keys(openapi.components.schemas['SessionUsageRate']!.properties ?? {});
    expect([...fields.keys()].sort()).not.toEqual(wire.sort());
  });
});

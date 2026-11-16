/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The context breakdown call (specs/REST-Service/API.md § Context Breakdown;
 * milestone M12b of the status-row plan) and the guard that keeps the client's
 * hand-written `ContextBreakdown*` types equal to the contract.
 *
 * Mocks, justified: the client's `fetch` is replaced by a recording fake,
 * because this package is covered without a server; the endpoint's real
 * behaviour is covered by the Rust suite (`context_breakdown_hub`) and the
 * WebUI's Playwright spec against the real route. The drift guard mocks
 * nothing: it parses the real `src/types.ts` with the TypeScript compiler and
 * the real `public-repo/api/openapi.json`, which is generated from
 * `ah-rest-api-contract`.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import * as ts from 'typescript';
import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import { ApiClientError, readContextBreakdownRefusal } from '../src/errors.js';

const BASE = 'http://example.test/api/v1';

function clientAnswering(status: number, body: unknown, headers: Record<string, string> = {}) {
  const fetchMock = vi.fn(
    async () =>
      new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json', ...headers },
      }),
  );
  const client = new ApiClient({ baseUrl: BASE, fetch: fetchMock as unknown as typeof fetch });
  return { client, urls: () => fetchMock.mock.calls.map(([url]) => String(url)) };
}

describe('the context breakdown call', () => {
  it('asks the session route, naming the request and asking for a recompute only when told', async () => {
    const answer = { sessionId: 'ses 1', requestId: 'req_1' };
    const { client, urls } = clientAnswering(200, answer);

    expect(await client.getContextBreakdown('ses 1')).toEqual(answer);
    await client.getContextBreakdown('ses 1', { requestId: 'req_1' });
    await client.getContextBreakdown('ses 1', { requestId: 'req 2', refresh: true });
    await client.getContextBreakdown('ses 1', { requestId: 'req_3', refresh: false });

    expect(urls()).toEqual([
      `${BASE}/sessions/ses%201/context-breakdown`,
      `${BASE}/sessions/ses%201/context-breakdown?requestId=req_1`,
      `${BASE}/sessions/ses%201/context-breakdown?requestId=req+2&refresh=true`,
      `${BASE}/sessions/ses%201/context-breakdown?requestId=req_3`,
    ]);
  });

  it('reads a refusal back as its status, code and the code own fields', async () => {
    const cases: Array<[number, Record<string, unknown>, Record<string, unknown>]> = [
      [409, { code: 'request_superseded', latestRequestId: 'req_9' }, { latestRequestId: 'req_9' }],
      [410, { code: 'body_unavailable', reason: 'session_ended' }, { reason: 'session_ended' }],
      [429, { code: 'too_many_requests', retryAfterSeconds: 42 }, { retryAfterSeconds: 42 }],
      [503, { code: 'holder_unreachable' }, {}],
      [404, { code: 'session_not_found' }, {}],
    ];
    for (const [status, body, own] of cases) {
      const { client } = clientAnswering(status, {
        type: 'x',
        title: 'Context Breakdown Unavailable',
        status,
        detail: 'd',
        ...body,
      });
      const error = await client.getContextBreakdown('ses-1').then(
        () => undefined,
        (caught: unknown) => caught,
      );
      expect(error, `status ${status} rejects`).toBeInstanceOf(ApiClientError);
      expect(readContextBreakdownRefusal(error)).toEqual({
        status,
        code: body['code'],
        ...own,
      });
    }
  });

  it('reads a refusal without a code by its status, and a failed request as status 0', () => {
    expect(
      readContextBreakdownRefusal(
        new ApiClientError('Forbidden', 401, {
          type: 't',
          title: 'Forbidden',
          status: 401,
          detail: '',
        }),
      ),
    ).toEqual({ status: 401 });
    expect(readContextBreakdownRefusal(new TypeError('Failed to fetch'))).toEqual({ status: 0 });
    // A member of the wrong type is not trusted.
    const odd = new ApiClientError('x', 429, {
      type: 't',
      title: 'x',
      status: 429,
      detail: '',
      code: 7,
      retryAfterSeconds: 'soon',
    } as never);
    expect(readContextBreakdownRefusal(odd)).toEqual({ status: 429 });
  });
});

// ---------------------------------------------------------------------------
// The types equal the contract
// ---------------------------------------------------------------------------

interface SchemaObject {
  properties?: Record<string, unknown>;
  required?: string[];
  enum?: string[];
  oneOf?: SchemaObject[];
}

const openapi = JSON.parse(
  readFileSync(fileURLToPath(new URL('../../../public-repo/api/openapi.json', import.meta.url)), {
    encoding: 'utf8',
  }),
) as { components: { schemas: Record<string, SchemaObject> } };

const typesPath = fileURLToPath(new URL('../src/types.ts', import.meta.url));
const typesFile = ts.createSourceFile(
  typesPath,
  readFileSync(typesPath, { encoding: 'utf8' }),
  ts.ScriptTarget.ES2022,
  true,
);

/** `[name, optional]` of the property signatures of a members list. */
function fieldsOf(members: ts.NodeArray<ts.TypeElement>): Map<string, boolean> {
  const fields = new Map<string, boolean>();
  for (const member of members) {
    if (ts.isPropertySignature(member) && member.name && ts.isIdentifier(member.name)) {
      fields.set(member.name.text, member.questionToken !== undefined);
    }
  }
  return fields;
}

function interfaceFields(): Map<string, Map<string, boolean>> {
  const interfaces = new Map<string, Map<string, boolean>>();
  typesFile.forEachChild(node => {
    if (ts.isInterfaceDeclaration(node)) interfaces.set(node.name.text, fieldsOf(node.members));
  });
  return interfaces;
}

/** The type alias `name`'s declared type, when it is one. */
function aliasType(name: string): ts.TypeNode | undefined {
  let found: ts.TypeNode | undefined;
  typesFile.forEachChild(node => {
    if (ts.isTypeAliasDeclaration(node) && node.name.text === name) found = node.type;
  });
  return found;
}

/** The string literals of an alias such as `'a' | 'b'`. */
function literalsOf(name: string): string[] {
  const type = aliasType(name);
  expect(type, `type alias ${name} in src/types.ts`).toBeDefined();
  const types = ts.isUnionTypeNode(type!) ? type.types : [type!];
  return types.map(member => {
    expect(ts.isLiteralTypeNode(member) && ts.isStringLiteral(member.literal)).toBe(true);
    return ((member as ts.LiteralTypeNode).literal as ts.StringLiteral).text;
  });
}

/** TypeScript interface of the client, schema of the contract. */
const MIRRORED: Array<[string, string]> = [
  ['ContextBreakdown', 'ContextBreakdown'],
  ['ContextBreakdownWindow', 'ContextBreakdownWindow'],
  ['ContextBreakdownTokens', 'ContextBreakdownTokens'],
  ['ContextBreakdownCounting', 'ContextBreakdownCounting'],
  ['ContextBreakdownPart', 'ContextBreakdownPart'],
  ['ContextBreakdownToolSet', 'ContextBreakdownToolSet'],
  ['ContextBreakdownLineRange', 'ContextBreakdownLineRange'],
  ['ContextBreakdownFile', 'ContextBreakdownFile'],
  ['ContextBreakdownFilesOmitted', 'ContextBreakdownFilesOmitted'],
  ['ContextBreakdownOtherToolResults', 'ContextBreakdownOtherToolResults'],
  ['ContextBreakdownCache', 'ContextBreakdownCache'],
  ['ContextBreakdownPriceBasis', 'ContextBreakdownPriceBasis'],
  ['ContextBreakdownProblem', 'ContextBreakdownProblem'],
];

function requiredOf(schema: SchemaObject): Set<string> {
  return new Set(schema.required ?? []);
}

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
    const required = requiredOf(schema!);
    const optionalInClient = [...fields!].filter(([, optional]) => optional).map(([key]) => key);
    const optionalOnWire = wire.filter(key => !required.has(key));
    expect(optionalInClient.sort()).toEqual(optionalOnWire);
  });

  it.each([
    ['ContextBreakdownCountingMethod', 'ContextBreakdownCountingMethod'],
    ['ContextBreakdownCountingReason', 'ContextBreakdownCountingReason'],
    ['ContextBreakdownPartKind', 'ContextBreakdownPartKind'],
    ['ContextBreakdownCacheLifetime', 'ContextBreakdownCacheLifetime'],
    ['ContextBreakdownErrorCode', 'ContextBreakdownErrorCode'],
    ['ContextBodyUnavailableReason', 'ContextBodyUnavailableReason'],
  ])('%s lists the contract enum %s values', (name, schemaName) => {
    const wire = openapi.components.schemas[schemaName]?.enum;
    expect(wire, `enum ${schemaName} in openapi.json`).toBeDefined();
    expect(wire!.length).toBeGreaterThan(0);
    expect([...literalsOf(name)].sort()).toEqual([...wire!].sort());
  });

  it('ContextBreakdownLargestItem has the contract variants and their fields', () => {
    const type = aliasType('ContextBreakdownLargestItem');
    expect(type && ts.isUnionTypeNode(type)).toBe(true);
    const variants = (type as ts.UnionTypeNode).types.map(member => {
      expect(ts.isTypeLiteralNode(member)).toBe(true);
      return fieldsOf((member as ts.TypeLiteralNode).members);
    });
    const wire = openapi.components.schemas['ContextBreakdownLargestItem']?.oneOf ?? [];
    expect(wire.length).toBe(2);
    expect(variants.length).toBe(wire.length);
    for (const schema of wire) {
      const keys = Object.keys(schema.properties ?? {}).sort();
      const match = variants.find(fields => [...fields.keys()].sort().join() === keys.join());
      expect(match, `a client variant with the fields ${keys.join(', ')}`).toBeDefined();
      const required = requiredOf(schema);
      expect(keys.filter(key => !required.has(key))).toEqual(
        [...match!].filter(([, optional]) => optional).map(([key]) => key),
      );
    }
  });

  it('would fail if a field were added on one side only (negative control)', () => {
    const fields = new Map(interfaces.get('ContextBreakdownCache'));
    fields.set('invented', false);
    const wire = Object.keys(openapi.components.schemas['ContextBreakdownCache']!.properties ?? {});
    expect([...fields.keys()].sort()).not.toEqual(wire.sort());
    // ... and an enum value added on one side only.
    expect([...literalsOf('ContextBreakdownCacheLifetime'), 'invented'].sort()).not.toEqual(
      [...(openapi.components.schemas['ContextBreakdownCacheLifetime']?.enum ?? [])].sort(),
    );
  });
});

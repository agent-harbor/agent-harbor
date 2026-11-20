/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The account switch call (specs/REST-Service/API.md § Switch Session Account;
 * milestone M12c of the status-row plan), the reading of its refusals, and the
 * guard that keeps the client's hand-written `AccountRunway*` and
 * `AccountSwitch*` types equal to the contract.
 *
 * Mocks, justified: the client's `fetch` is replaced by a recording fake,
 * because this package is covered without a server; the route's real behaviour
 * is covered by the Rust suites and the WebUI's Playwright spec. The drift
 * guard mocks nothing: it parses the real `src/types.ts` with the TypeScript
 * compiler and the real `public-repo/api/openapi.json`, which is generated from
 * `ah-rest-api-contract`.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import * as ts from 'typescript';
import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import { ApiClientError, readAccountSwitchFailure } from '../src/errors.js';

const BASE = 'http://example.test/api/v1';

function clientAnswering(status: number, body: unknown) {
  const fetchMock = vi.fn(
    async (_url: unknown, _init?: RequestInit) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
      }),
  );
  const client = new ApiClient({ baseUrl: BASE, fetch: fetchMock as unknown as typeof fetch });
  return { client, calls: () => fetchMock.mock.calls };
}

describe('the account switch call', () => {
  it('posts the target account alone, or the strategy alone, to the session route', async () => {
    const answer = { previous_account: 'work', account: 'backup' };
    const { client, calls } = clientAnswering(200, answer);

    expect(await client.postAccountSwitch('ses 1', { target_account: 'backup' })).toEqual(answer);
    await client.postAccountSwitch('ses 1', { strategy: 'highest-limit' });

    const [first, second] = calls();
    expect(String(first?.[0])).toBe(`${BASE}/sessions/ses%201/account-switch`);
    expect(first?.[1]?.method).toBe('POST');
    expect(JSON.parse(String(first?.[1]?.body))).toEqual({ target_account: 'backup' });
    expect(JSON.parse(String(second?.[1]?.body))).toEqual({ strategy: 'highest-limit' });
  });

  it('reads a refusal back as its status, its 409 reason and its error code', async () => {
    const cases: Array<[number, Record<string, unknown>, Record<string, unknown>]> = [
      [409, { reason: 'pinned', message: 'm' }, { reason: 'pinned' }],
      [409, { reason: 'no_alternate', message: 'm' }, { reason: 'no_alternate' }],
      [409, { reason: 'target_not_permitted', message: 'm' }, { reason: 'target_not_permitted' }],
      [
        400,
        { error: 'unknown_strategy', message: 'm', strategies: [] },
        { code: 'unknown_strategy' },
      ],
      [503, { error: 'holder_unreachable' }, { code: 'holder_unreachable' }],
      [504, { error: 'holder_timeout' }, { code: 'holder_timeout' }],
      [429, { error: 'switch_in_progress' }, { code: 'switch_in_progress' }],
      [502, {}, {}],
    ];
    for (const [status, body, own] of cases) {
      const { client } = clientAnswering(status, body);
      const error = await client.postAccountSwitch('ses-1', { strategy: 'balanced' }).then(
        () => undefined,
        (caught: unknown) => caught,
      );
      expect(error, `status ${status} rejects`).toBeInstanceOf(ApiClientError);
      expect(readAccountSwitchFailure(error)).toEqual({ status, ...own });
    }
  });

  it('reads a failed request as status 0 and trusts no member of the wrong type', () => {
    expect(readAccountSwitchFailure(new TypeError('Failed to fetch'))).toEqual({ status: 0 });
    const odd = new ApiClientError('x', 409, {
      type: 't',
      title: 'x',
      status: 409,
      detail: '',
      reason: 'invented',
      error: 7,
    } as never);
    expect(readAccountSwitchFailure(odd)).toEqual({ status: 409 });
  });
});

// ---------------------------------------------------------------------------
// The types equal the contract
// ---------------------------------------------------------------------------

interface SchemaObject {
  properties?: Record<string, unknown>;
  required?: string[];
  enum?: string[];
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

/** The string literals of an alias such as `'a' | 'b'`. */
function literalsOf(name: string): string[] {
  let found: ts.TypeNode | undefined;
  typesFile.forEachChild(node => {
    if (ts.isTypeAliasDeclaration(node) && node.name.text === name) found = node.type;
  });
  expect(found, `type alias ${name} in src/types.ts`).toBeDefined();
  const types = ts.isUnionTypeNode(found!) ? found.types : [found!];
  return types.map(member => {
    expect(ts.isLiteralTypeNode(member) && ts.isStringLiteral(member.literal)).toBe(true);
    return ((member as ts.LiteralTypeNode).literal as ts.StringLiteral).text;
  });
}

/** TypeScript interface of the client, schema of the contract. */
const MIRRORED: Array<[string, string]> = [
  ['AccountRunway', 'AccountRunway'],
  ['AccountRunways', 'AccountRunways'],
  ['AccountSwitchRequest', 'AccountSwitchRequest'],
  ['AccountSwitchResponse', 'AccountSwitchResponse'],
  ['AccountSwitchRefusal', 'AccountSwitchRefusal'],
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

  it('AccountLimits carries the contract `runway` member', () => {
    expect(Object.keys(openapi.components.schemas['AccountLimits']!.properties ?? {})).toContain(
      'runway',
    );
    expect(interfaces.get('AccountLimits')?.get('runway')).toBe(true);
  });

  it('AccountSwitchRefusalReason lists the contract enum values', () => {
    const wire = openapi.components.schemas['AccountSwitchRefusalReason']?.enum;
    expect(wire).toBeDefined();
    expect(wire!.length).toBeGreaterThan(0);
    expect([...literalsOf('AccountSwitchRefusalReason')].sort()).toEqual([...wire!].sort());
  });

  it('would fail if a field were added on one side only (negative control)', () => {
    const fields = new Map(interfaces.get('AccountSwitchRequest'));
    fields.set('invented', false);
    const wire = Object.keys(openapi.components.schemas['AccountSwitchRequest']!.properties ?? {});
    expect([...fields.keys()].sort()).not.toEqual(wire.sort());
    expect([...literalsOf('AccountSwitchRefusalReason'), 'invented'].sort()).not.toEqual(
      [...(openapi.components.schemas['AccountSwitchRefusalReason']?.enum ?? [])].sort(),
    );
  });
});

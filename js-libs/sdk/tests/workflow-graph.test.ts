/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The SDK port of workflow-graph validation against the shared golden
 * fixtures (`crates/ah-rest-api-contract/tests/fixtures/workflow-graphs/`) —
 * `specs/Graph-Workflows.md` §"Graph validation", milestone GW3.
 *
 * The Rust suite (`workflow_graph_fixtures.rs`) runs the same files against
 * the server's validator, so a fixture passing here and there means both give
 * the document the same diagnostics, canonical bytes and digest. No double
 * stands in for the validator: the fixtures are real documents.
 *
 * The SDK's SHA-256 is checked against the FIPS 180-4 vectors and
 * `node:crypto`, and the browser-safety claim (no Node built-in on the static
 * import graph of the SDK's entry point) against the real sources, read with
 * the TypeScript compiler's own parser.
 *
 * `negotiateWorkflowGraph` is checked against a stubbed `fetch` because the
 * case under test — a server that does not read this SDK's schema version —
 * cannot be provoked from a real server; the positive negotiation runs against
 * the real server in `e2e_gw_builder_validation_and_roundtrip`
 * (`crates/ah-rest-server/tests/gw_builder.rs`).
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { createHash, randomBytes } from 'node:crypto';
import { appendFileSync, existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { builtinModules } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import * as ts from 'typescript';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  GRAPH_DIAGNOSTIC_CODES,
  TaskOrchestrationSDK,
  UnsupportedContract,
  canonicalJson,
  canonicalWorkflowDefinition,
  canonicalWorkflowLayout,
  defaultWorkflowGraphContract,
  formatNumber,
  sha256Hex,
  validateWorkflowDefinition,
  validateWorkflowLayout,
  type GraphDiagnostic,
  type GraphValidationContext,
} from '../src/index.js';

const FIXTURES = resolve(
  __dirname,
  '../../../crates/ah-rest-api-contract/tests/fixtures/workflow-graphs',
);

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-sdk-workflow-graph-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

interface Fixture {
  description: string;
  definition?: unknown;
  /** The definition as JSON text, parsed here by `JSON.parse`. */
  definitionText?: string;
  layout?: unknown;
  layoutText?: string;
  context?: {
    schemaVersions?: number[];
    nodeKinds?: string[];
    expressionOperators?: string[];
    limits?: { nodes: number; depth: number };
    assets?: Record<string, string>;
  };
  expect: {
    diagnostics: Array<{ code: string; field: string; node?: string }>;
    layoutDiagnostics?: Array<{ code: string; field: string; node?: string }>;
    canonical?: string;
    digest?: string;
    layoutCanonical?: string;
  };
}

/** A fixture's `key` document: the value, or its `<key>Text` parsed with `JSON.parse`. */
function documentOf(fixture: Fixture, key: 'definition' | 'layout'): unknown {
  const text = fixture[`${key}Text`];
  return text !== undefined ? JSON.parse(text) : fixture[key];
}

function triples(list: Array<{ code: string; field: string; node?: string }>): string[] {
  return list.map(d => JSON.stringify([d.code, d.field, d.node ?? null])).sort();
}

function contextOf(fixture: Fixture): GraphValidationContext {
  const base = defaultWorkflowGraphContract();
  const c = fixture.context ?? {};
  const context: GraphValidationContext = {
    contract: {
      schemaVersions: c.schemaVersions ?? base.schemaVersions,
      nodeKinds: c.nodeKinds ?? base.nodeKinds,
      expressionOperators: c.expressionOperators ?? base.expressionOperators,
    },
  };
  if (c.limits) context.limits = c.limits;
  if (c.assets) context.assets = new Map(Object.entries(c.assets));
  return context;
}

const fixtureNames = readdirSync(FIXTURES)
  .filter(name => name.endsWith('.json'))
  .sort();

describe('workflow-graph golden fixtures', () => {
  it('has the shared corpus', () => {
    expect(fixtureNames.length).toBeGreaterThanOrEqual(20);
  });

  for (const name of fixtureNames) {
    it(`agrees with the server's validator on ${name}`, () => {
      const fixture = JSON.parse(readFileSync(join(FIXTURES, name), 'utf8')) as Fixture;
      const definition = documentOf(fixture, 'definition');
      const diagnostics = validateWorkflowDefinition(definition, contextOf(fixture));
      log(JSON.stringify(diagnostics, null, 2));
      expect(triples(diagnostics)).toEqual(triples(fixture.expect.diagnostics));
      for (const d of diagnostics) expect(GRAPH_DIAGNOSTIC_CODES).toContain(d.code);

      const layout = documentOf(fixture, 'layout');
      if (layout !== undefined) {
        const layoutDiagnostics = validateWorkflowLayout(definition, layout);
        log(JSON.stringify(layoutDiagnostics, null, 2));
        expect(triples(layoutDiagnostics)).toEqual(triples(fixture.expect.layoutDiagnostics ?? []));
        if (layoutDiagnostics.length === 0 && diagnostics.length === 0) {
          expect(canonicalWorkflowLayout(layout as never)).toBe(fixture.expect.layoutCanonical);
        }
      }

      if (diagnostics.length === 0) {
        const { canonical, digest } = canonicalWorkflowDefinition(
          definition as Record<string, unknown>,
        );
        log(canonical);
        expect(canonical).toBe(fixture.expect.canonical);
        expect(digest).toBe(fixture.expect.digest);
        // A fixpoint: the canonical bytes re-read and re-serialized are themselves.
        const again = canonicalWorkflowDefinition(JSON.parse(canonical) as Record<string, unknown>);
        expect(again.canonical).toBe(canonical);
      } else {
        expect(fixture.expect.canonical).toBeUndefined();
      }
    });
  }
});

describe('canonical JSON', () => {
  it('writes numbers as ECMAScript does, the form the server and Python reproduce', () => {
    const cases: Array<[number, string]> = [
      [1.5, '1.5'],
      [12.0, '12'],
      [-0, '0'],
      [1e21, '1e+21'],
      [1e20, '100000000000000000000'],
      [0.000001, '0.000001'],
      [1e-7, '1e-7'],
      [5e-324, '5e-324'],
      [8.1499e-21, '8.1499e-21'],
      [123456.789, '123456.789'],
      [-2.5e-300, '-2.5e-300'],
      [0.1, '0.1'],
      [0, '0'],
      // Exact ties between two shortest candidates go to the even digit.
      [799540469811010.25, '799540469811010.2'],
      [890806725418555.75, '890806725418555.8'],
    ];
    for (const [value, expected] of cases) expect(formatNumber(value)).toBe(expected);
    expect(() => formatNumber(Number.NaN)).toThrow(TypeError);
  });

  it('writes numbers by value, keys by code point', () => {
    expect(canonicalJson({ b: 1, a: [2 ** 52, -3, 1e-7, 0.5, -0] })).toBe(
      '{"a":[4503599627370496,-3,1e-7,0.5,0],"b":1}',
    );
    // UTF-16 order would put the astral key first; code-point order does not.
    expect(canonicalJson({ '\u{1D11E}': 1, '￿': 2 })).toBe('{"￿":2,"\u{1D11E}":1}');
    expect(canonicalJson('q"\\\n\u0001 é')).toBe('"q\\"\\\\\\n\\u0001 é"');
  });

  it('keeps layout out of the definition and writes coordinates as numbers', () => {
    expect(canonicalWorkflowLayout({ nodes: { a: { x: 0, y: 1.5 } } })).toBe(
      '{"nodes":{"a":{"x":0,"y":1.5}}}',
    );
    expect(canonicalWorkflowLayout({ nodes: {}, collapsed: ['s'] })).toBe(
      '{"collapsed":["s"],"nodes":{}}',
    );
  });

  it('refuses integers JavaScript cannot hold exactly, and non-finite numbers', () => {
    const definition = {
      id: 'w',
      schemaVersion: 1,
      unknown: true,
      body: {
        kind: 'extension',
        id: 'x',
        extension: 'acme.x',
        version: '1',
        payload: { big: 2 ** 53, inf: Number.POSITIVE_INFINITY, nan: Number.NaN, ok: 2 ** 53 - 1 },
      },
    };
    expect(validateWorkflowDefinition(definition).map(d => [d.code, d.field, d.node])).toEqual([
      ['malformed', 'body.payload.big', 'x'],
      ['malformed', 'body.payload.inf', 'x'],
      ['malformed', 'body.payload.nan', 'x'],
    ]);
    // A layout coordinate is any finite double.
    const valid = { id: 'w', schemaVersion: 1, body: definition.body };
    expect(
      validateWorkflowLayout(valid, {
        nodes: { x: { x: Number.POSITIVE_INFINITY, y: 2 ** 60 } },
      }).map(d => [d.code, d.field]),
    ).toEqual([['malformed', 'nodes.x.x']]);
  });
});

describe('SHA-256', () => {
  it('matches the FIPS 180-4 examples and node:crypto', () => {
    expect(sha256Hex('')).toBe('e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855');
    expect(sha256Hex('abc')).toBe(
      'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad',
    );
    // cspell:disable-next-line -- the FIPS 180-4 two-block example message.
    expect(sha256Hex('abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq')).toBe(
      '248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1',
    );
    // Every padding boundary (55, 56, 63, 64 bytes, …) and multi-block input.
    for (const length of [1, 55, 56, 57, 63, 64, 65, 119, 120, 1000, 131_072]) {
      const bytes = new Uint8Array(randomBytes(length));
      expect(sha256Hex(bytes), `${length} bytes`).toBe(
        createHash('sha256').update(bytes).digest('hex'),
      );
    }
    expect(sha256Hex('é𝄞')).toBe(createHash('sha256').update('é𝄞', 'utf8').digest('hex'));
  });
});

describe('browser safety', () => {
  /**
   * The static import graph of the SDK's entry point, read with the
   * TypeScript parser: every `import`/`export … from` a bundler must follow
   * (type-only imports are erased, and `import()` calls are lazy, which is
   * how `pinScriptAsset` reaches `node:fs` only when called in Node).
   */
  function staticImports(entry: string): Map<string, string[]> {
    const graph = new Map<string, string[]>();
    const pending = [entry];
    while (pending.length > 0) {
      const file = pending.pop()!;
      if (graph.has(file)) continue;
      const source = ts.createSourceFile(
        file,
        readFileSync(file, 'utf8'),
        ts.ScriptTarget.Latest,
        true,
      );
      const specifiers: string[] = [];
      for (const statement of source.statements) {
        if (ts.isImportDeclaration(statement)) {
          if (statement.importClause?.isTypeOnly) continue;
          specifiers.push((statement.moduleSpecifier as ts.StringLiteral).text);
        } else if (ts.isExportDeclaration(statement) && statement.moduleSpecifier) {
          if (statement.isTypeOnly) continue;
          specifiers.push((statement.moduleSpecifier as ts.StringLiteral).text);
        }
      }
      graph.set(file, specifiers);
      for (const specifier of specifiers) {
        if (!specifier.startsWith('.')) continue;
        const target = resolve(dirname(file), specifier.replace(/\.js$/, '.ts'));
        expect(existsSync(target), `${file} imports ${specifier}`).toBe(true);
        pending.push(target);
      }
    }
    return graph;
  }

  it('loads without Node built-ins: no static import of one from the entry point', () => {
    const graph = staticImports(resolve(__dirname, '../src/index.ts'));
    log(JSON.stringify([...graph], null, 2));
    expect([...graph.keys()].map(f => f.slice(f.lastIndexOf('/') + 1)).sort()).toEqual(
      expect.arrayContaining([
        'index.ts',
        'sha256.ts',
        'workflow-contract.ts',
        'workflow-graph.ts',
      ]),
    );
    const builtins = new Set(builtinModules);
    const offenders = [...graph].flatMap(([file, specifiers]) =>
      specifiers
        .filter(s => s.startsWith('node:') || builtins.has(s) || builtins.has(s.split('/')[0]!))
        .map(s => `${file}: ${s}`),
    );
    expect(offenders).toEqual([]);
  });
});

describe('validation entry points', () => {
  it('refuses a non-object document and reports every diagnostic sorted', () => {
    expect(validateWorkflowDefinition(42)).toEqual([
      { code: 'malformed', field: '', message: 'a workflow definition must be a JSON object' },
    ]);
    const diagnostics: GraphDiagnostic[] = validateWorkflowDefinition({
      schemaVersion: 1,
      zz: 1,
      aa: 2,
    });
    expect(diagnostics.map(d => d.field)).toEqual(['aa', 'body', 'id', 'zz']);
  });
});

describe('negotiateWorkflowGraph', () => {
  function sdkAnswering(body: unknown): TaskOrchestrationSDK {
    return new TaskOrchestrationSDK({
      baseUrl: 'http://sdk.invalid/api/v1',
      token: 'token',
      fetch: (async () =>
        new Response(JSON.stringify(body), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        })) as typeof fetch,
    });
  }

  const limits = { memoryPerFileBytes: 1, memoryTotalBytes: 1, graphNodes: 100, graphDepth: 8 };

  it('returns the server context when it reads this schema version', async () => {
    const contract = defaultWorkflowGraphContract();
    const sdk = sdkAnswering({
      version: '1',
      taskId: 't',
      capabilities: [],
      contracts: {
        operations: { versions: [1], kinds: [], lifecycle: [] },
        workflowGraph: contract,
        workflowRegistry: { versions: [1] },
      },
      limits,
    });
    expect(await sdk.negotiateWorkflowGraph()).toEqual({
      contract,
      limits: { nodes: 100, depth: 8 },
    });
  });

  it('refuses a server that does not read this schema version, or predates graphs', async () => {
    for (const contracts of [
      {
        operations: { versions: [1], kinds: [], lifecycle: [] },
        workflowGraph: { schemaVersions: [2], nodeKinds: [], expressionOperators: [] },
        workflowRegistry: { versions: [1] },
      },
      undefined,
    ]) {
      const sdk = sdkAnswering({ version: '1', taskId: 't', capabilities: [], contracts, limits });
      const error = await sdk.negotiateWorkflowGraph().catch((e: unknown) => e);
      log(String(error));
      expect(error).toBeInstanceOf(UnsupportedContract);
      expect((error as UnsupportedContract).code).toBe('unsupported_contract_version');
    }
  });
});

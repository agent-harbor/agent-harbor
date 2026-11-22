/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The typed graph constructors (`src/graph.ts`) — `specs/Graph-Workflows.md`
 * §"Graph definition and builder", milestone GW3.
 *
 * No test doubles: builder programs run here as written, assets are real
 * files in a temporary directory, and validation is the shared SDK's port of
 * the server's validator. Whether the server's own validator agrees with what
 * these programs emit is `e2e_gw_builder_validation_and_roundtrip`
 * (`crates/ah-rest-server/tests/gw_builder.rs`), which runs builder programs
 * as processes.
 *
 * Compile-time claims (typed ports, closure-free expression slots) are
 * checked by `tsc -p tsconfig.eslint.json`, which `just test-workflow-sdk`
 * runs; the `@ts-expect-error` lines below fail that check if a claim stops
 * holding.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import {
  appendFileSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
  mkdirSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createHash } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { defaultWorkflowGraphContract } from '@agent-harbor/sdk';
import {
  GraphBuildError,
  action,
  and,
  compileGraph,
  condition,
  defineGraph,
  eq,
  exists,
  extension,
  forEach,
  ge,
  inputRef,
  length,
  literal,
  observe,
  parallel,
  ref,
  repeatUntil,
  script,
  sequence,
  session,
  stateRef,
  validateGraph,
  waitForDeadline,
  waitForEvent,
  waitForHuman,
  waitForNode,
  workflow,
  writeGraph,
  type WorkflowGraph,
} from '../src/index.js';

const FIXTURES = resolve(
  __dirname,
  '../../../crates/ah-rest-api-contract/tests/fixtures/workflow-graphs',
);

let logPath = '';
let failed = false;
let scratch = '';

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-workflow-sdk-graph-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  scratch = mkdtempSync(join(tmpdir(), 'ah-workflow-sdk-graph-'));
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  rmSync(scratch, { recursive: true, force: true });
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

function fixture(name: string): {
  expect: { canonical: string; digest: string; layoutCanonical?: string };
} {
  return JSON.parse(readFileSync(join(FIXTURES, `${name}.json`), 'utf8'));
}

const Divergence = {
  type: 'object',
  required: ['commitsAhead'],
  properties: { commitsAhead: { type: 'integer' }, commitsBehind: { type: 'integer' } },
} as const;

/** The spec's promotion program, written with the constructors. */
function promotion(positions = true): Promise<WorkflowGraph> {
  const divergence = observe('divergence', 'repository.branch-divergence', {
    input: { repository: inputRef('repository') },
    outputSchema: Divergence,
    ...(positions ? { position: { x: 120.5, y: 40 } } : {}),
  });
  return defineGraph({
    id: 'agents-promotion',
    description: 'Promote agents to dev until nothing is ahead.',
    inputSchema: {
      type: 'object',
      required: ['repository'],
      properties: { repository: { type: 'string' } },
    },
    body: repeatUntil('promote', {
      maxIterations: 5,
      carried: [{ name: 'rounds', initial: 0, next: stateRef('rounds') }],
      body: sequence(
        'round',
        [
          workflow('campaign', 'agents-to-dev@rev-1', {
            input: { repository: inputRef('repository'), round: stateRef('rounds') },
          }),
          divergence,
        ],
        { collapsed: positions },
      ),
      until: eq(divergence.out('commitsAhead'), 0),
      ...(positions ? { position: { x: 0, y: 0 } } : {}),
    }),
    output: divergence.out('commitsBehind'),
    policies: { resources: { maxIterations: 10 } },
  });
}

describe('defineGraph', () => {
  it('compiles the spec program to the canonical bytes and digest the server computes', async () => {
    const compiled = compileGraph(await promotion());
    log(compiled.definition);
    const golden = fixture('valid-promotion-loop').expect;
    expect(compiled.definition).toBe(golden.canonical);
    expect(compiled.digest).toBe(golden.digest);
    expect(compiled.layout).toBe(golden.layoutCanonical);
    expect(compiled.layout).toBe(
      '{"collapsed":["round"],"nodes":{"divergence":{"x":120.5,"y":40},"promote":{"x":0,"y":0}}}',
    );
  });

  it('keeps layout out of the execution identity', async () => {
    const placed = compileGraph(await promotion(true));
    const unplaced = compileGraph(await promotion(false));
    expect(unplaced.digest).toBe(placed.digest);
    expect(unplaced.definition).toBe(placed.definition);
    expect(unplaced.layout).toBe('{"nodes":{}}');
    expect(placed.layout).not.toBe(unplaced.layout);
  });

  it('constructs data and executes nothing', async () => {
    const graph = await promotion();
    expect(JSON.parse(JSON.stringify(graph.definition))).toEqual(graph.definition);
    expect(graph.definition.body.kind).toBe('repeatUntil');
  });

  it('reports closures and other unserializable values with their node and field', async () => {
    let caught: unknown;
    try {
      await defineGraph({
        id: 'closures',
        body: sequence('main', [
          condition('gate', (() => true) as never, { whenTrue: extension('x', 'acme.x', '1') }),
          session('review', {
            role: 'reviewer',
            prompt: 'p',
            input: {
              callback: ((value: unknown) => value) as never,
              when: literal({ at: new Date(0) } as never),
              ratio: Number.NaN,
              items: [1, undefined] as never,
              big: 10n as never,
            },
          }),
          repeatUntil('loop', {
            maxIterations: 2,
            body: extension('y', 'acme.x', '1'),
            until: and(eq(ref('y'), 1), (() => false) as never),
          }),
        ]),
      });
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(GraphBuildError);
    const diagnostics = (caught as GraphBuildError).diagnostics;
    log(JSON.stringify(diagnostics, null, 2));
    expect(diagnostics.map(d => [d.code, d.field, d.node])).toEqual([
      ['unserializable', 'body.steps[0].test', 'gate'],
      ['unserializable', 'body.steps[1].input.big.value', 'review'],
      ['unserializable', 'body.steps[1].input.callback', 'review'],
      ['unserializable', 'body.steps[1].input.items.value[1]', 'review'],
      ['unserializable', 'body.steps[1].input.ratio.value', 'review'],
      ['unserializable', 'body.steps[1].input.when.value.at', 'review'],
      ['unserializable', 'body.steps[2].until.args[1]', 'loop'],
    ]);
  });

  it('reports a cyclic literal instead of looping', async () => {
    const cyclic: Record<string, unknown> = {};
    cyclic['self'] = cyclic;
    await expect(
      defineGraph({
        id: 'cyclic',
        body: session('s', { role: 'reviewer', prompt: 'p', input: { c: cyclic as never } }),
      }),
    ).rejects.toThrow(/cyclic/);
  });

  it('pins script assets from the asset root, honouring an explicit interpreter', async () => {
    mkdirSync(join(scratch, 'scripts'));
    writeFileSync(join(scratch, 'scripts/verify.mjs'), "console.log('verify');\n");
    writeFileSync(join(scratch, 'scripts/check'), 'echo check\n');
    const graph = await defineGraph({
      id: 'scripts',
      assetRoot: scratch,
      body: sequence('main', [
        script('verify', 'scripts/verify.mjs', { interpreter: 'node' }),
        script('check', 'scripts/check', { interpreter: 'sh' }),
        script('again', 'scripts/verify.mjs'),
      ]),
    });
    const digest = (text: string): string =>
      `sha256:${createHash('sha256').update(text).digest('hex')}`;
    expect(graph.definition.assets).toEqual([
      { path: 'scripts/verify.mjs', digest: digest("console.log('verify');\n") },
      { path: 'scripts/check', digest: digest('echo check\n'), interpreter: 'sh' },
    ]);
    expect(validateGraph(graph)).toEqual([]);

    // The pinned bytes are the bundle the graph is validated against: a
    // changed file is a different asset.
    const changed: WorkflowGraph = {
      ...graph,
      assets: new Map([...graph.assets, ['scripts/check', Buffer.from('echo changed\n')]]),
    };
    expect(validateGraph(changed).map(d => [d.code, d.field])).toEqual([
      ['asset_unavailable', 'assets[1].digest'],
    ]);
  });

  it('refuses to pin an asset it cannot read, or one outside the asset root', async () => {
    // Real files outside the root, reachable lexically (`../`) and through
    // symlinks inside it: none may be read.
    const root = join(scratch, 'root');
    mkdirSync(join(root, 'scripts'), { recursive: true });
    writeFileSync(join(scratch, 'outside.py'), 'print("outside")\n');
    symlinkSync(join(scratch, 'outside.py'), join(root, 'scripts', 'escape.py'));
    symlinkSync(scratch, join(root, 'scripts', 'up'));
    writeFileSync(join(root, 'scripts', 'real.py'), 'print("in")\n');
    symlinkSync(join(root, 'scripts', 'real.py'), join(root, 'scripts', 'alias.py'));
    let caught: unknown;
    try {
      await defineGraph({
        id: 'missing',
        assetRoot: root,
        body: sequence('main', [
          script('gone', 'scripts/gone.py'),
          script('parent-path', '../outside.py'),
          script('link', 'scripts/escape.py'),
          script('linked-dir', 'scripts/up/outside.py'),
          script('alias', 'scripts/alias.py'),
        ]),
      });
    } catch (error) {
      caught = error;
    }
    const diagnostics = (caught as GraphBuildError).diagnostics;
    log(JSON.stringify(diagnostics, null, 2));
    expect(diagnostics.map(d => [d.code, d.field, d.node])).toEqual([
      ['asset_unavailable', 'body.steps[0].asset', 'gone'],
      ['asset_unavailable', 'body.steps[1].asset', 'parent-path'],
      ['asset_unavailable', 'body.steps[2].asset', 'link'],
      ['asset_unavailable', 'body.steps[3].asset', 'linked-dir'],
    ]);
    expect(diagnostics[2]!.message).toMatch(/outside its asset root/);
    // A symlink that stays inside the root is pinned by its target's bytes.
    const inside = await defineGraph({
      id: 'inside',
      assetRoot: root,
      body: script('alias', 'scripts/alias.py'),
    });
    expect(inside.definition.assets).toEqual([
      {
        path: 'scripts/alias.py',
        digest: `sha256:${createHash('sha256').update('print("in")\n').digest('hex')}`,
      },
    ]);
  });

  it('builds every node kind with typed ports through waits and loop variables', async () => {
    const verdict = {
      type: 'object',
      required: ['verdict'],
      properties: { verdict: { enum: ['clean', 'dirty'] } },
    } as const;
    const a = session('review-a', { role: 'reviewer', prompt: 'Review A.', outputSchema: verdict });
    const b = session('review-b', { role: 'reviewer', prompt: 'Review B.', outputSchema: verdict });
    const afterA = waitForNode('after-a', a);
    const graph = await defineGraph({
      id: 'kinds',
      inputSchema: {
        type: 'object',
        properties: {
          deadline: { type: 'string' },
          items: {
            type: 'array',
            items: { type: 'object', properties: { path: { type: 'string' } } },
          },
        },
      },
      body: sequence('main', [
        parallel('reviews', [a, sequence('branch-b', [b, afterA])]),
        condition('clean', and(eq(a.out('verdict'), 'clean'), eq(afterA.out('verdict'), 'clean')), {
          whenTrue: action('notify', 'slack.post', { input: { text: 'merged' } }),
          whenFalse: waitForHuman('ask', 'Merge anyway?', { timeoutSeconds: 3600 }),
        }),
        forEach<{ path: string }>('per-item', {
          items: inputRef('items'),
          as: 'item',
          itemKey: 'path',
          maxConcurrency: 2,
          body: item =>
            session('fix', {
              role: 'implementation',
              prompt: 'Fix.',
              input: { path: item.ref('path') },
            }),
        }),
        waitForDeadline('until-deadline', inputRef('deadline')),
        waitForEvent('closed', 'ticket.closed', { correlation: inputRef('deadline') }),
        condition('enough', ge(length(ref('review-b')), 1), {
          whenTrue: extension('audit', 'acme.audit', '2'),
        }),
      ]),
      policies: { completion: { kind: 'outputPredicate', predicate: exists('review-b.verdict') } },
    });
    expect(validateGraph(graph)).toEqual([]);
    expect(graph.definition.body.kind).toBe('sequence');
  });

  it('computes a session prompt from an expression, and keeps a fixed one a string', async () => {
    const brief = session('brief', {
      role: 'planning',
      prompt: 'Write the brief.',
      outputSchema: { type: 'object', properties: { text: { type: 'string' } } } as const,
    });
    const graph = await defineGraph({
      id: 'computed-prompt',
      inputSchema: { type: 'object', properties: { goal: { type: 'string' } } },
      body: sequence('main', [
        brief,
        session('work', { role: 'implementation', prompt: brief.out('text') }),
        session('goal', { role: 'implementation', prompt: inputRef('goal') }),
      ]),
    });
    expect(validateGraph(graph)).toEqual([]);
    const steps = (graph.definition.body as { steps: Array<{ prompt: unknown }> }).steps;
    expect(steps.map(step => step.prompt)).toEqual([
      'Write the brief.',
      { op: 'ref', path: 'brief.text' },
      { op: 'ref', path: 'input.goal' },
    ]);
    // A computed prompt of another type is the validator's type_mismatch.
    const mistyped = await defineGraph({
      id: 'mistyped-prompt',
      body: sequence('main', [
        brief,
        session('work', { role: 'implementation', prompt: length(brief.out('text')) }),
      ]),
    });
    expect(validateGraph(mistyped).map(d => [d.code, d.field])).toEqual([
      ['type_mismatch', 'body.steps[1].prompt'],
    ]);
  });

  it('surfaces the validator diagnostics for cycles, scopes and narrowed contracts', async () => {
    const later = session('later', { role: 'reviewer', prompt: 'p' });
    const graph = await defineGraph({
      id: 'invalid',
      body: sequence('main', [
        session('early', { role: 'reviewer', prompt: 'p', input: { x: later.out() } }),
        forEach('each', {
          items: [1],
          as: 'it',
          itemKey: 'id',
          body: extension('x', 'acme.x', '1'),
        }),
        later,
      ]),
    });
    expect(validateGraph(graph).map(d => [d.code, d.field, d.node])).toEqual([
      ['dependency_cycle', 'body.steps[0].input.x.path', 'early'],
    ]);
    const narrowed = {
      contract: {
        ...defaultWorkflowGraphContract(),
        nodeKinds: defaultWorkflowGraphContract().nodeKinds.filter(k => k !== 'forEach'),
      },
    };
    let caught: unknown;
    try {
      compileGraph(graph, narrowed);
    } catch (error) {
      caught = error;
    }
    expect((caught as GraphBuildError).diagnostics.map(d => [d.code, d.field])).toEqual([
      ['unsupported_node_kind', 'body.steps[1].kind'],
    ]);
    const v2 = await defineGraph({ id: 'v2', schemaVersion: 2, body: later });
    expect(() => compileGraph(v2)).toThrow(/unsupported_schema_version/);
  });

  it('writes workflow.graph.json and workflow.layout.json', async () => {
    const compiled = await writeGraph(await promotion(), join(scratch, 'out'));
    expect(readFileSync(join(scratch, 'out/workflow.graph.json'), 'utf8')).toBe(
      `${compiled.definition}\n`,
    );
    expect(readFileSync(join(scratch, 'out/workflow.layout.json'), 'utf8')).toBe(
      `${compiled.layout}\n`,
    );
  });
});

// ---------------------------------------------------------------------------
// Compile-time claims (checked by `tsc -p tsconfig.eslint.json`)
// ---------------------------------------------------------------------------

export function typedPortsCompileTimeChecks(): void {
  const divergence = observe('d', 'repository.branch-divergence', { outputSchema: Divergence });
  divergence.out('commitsAhead');
  // @ts-expect-error -- the output schema declares no `commitsAheda`.
  divergence.out('commitsAheda');
  const untyped = session('s', { role: 'reviewer', prompt: 'p' });
  untyped.out('anything.at.all');
  // @ts-expect-error -- a closure is not an expression.
  condition('c', () => true, { whenTrue: untyped });
  // @ts-expect-error -- `wizard` is not a sub-session role.
  session('w', { role: 'wizard', prompt: 'p' });
}

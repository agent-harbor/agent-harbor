/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The shipped graph templates of `ah implement --loop rigid|smart` (GW5) are
 * VERSIONED, and are the loops they claim to be.
 *
 * - The committed files under `ah-lib/workflows/graphs/implement/` are exactly
 *   what the sources build now — the step bundle from
 *   `loops/graph/implement-steps.ts` and its imports, each revision from
 *   `loops/graph/implement-graph.ts` — so a change to either that was not
 *   regenerated (`just generate-shipped-graphs`) fails here.
 * - A published revision never changes: the revision history pins each
 *   `name@revision` to its definition digest, and a build that would give an
 *   old revision a new digest is refused.
 * - A loaded revision is re-verified against its digests; a tampered
 *   definition or step script is refused before anything runs.
 * - The graphs have the loops' shape: the phase sessions with their roles, in
 *   order; reviewers one at a time; milestones one at a time; no authoring or
 *   decision agent in rigid; exactly one Manager heartbeat, behind "not
 *   closed", in smart.
 *
 * Everything here is real: the esbuild bundle, the SDK's validator and
 * canonical serializer, the committed files.
 */

import * as fs from 'fs';
import * as path from 'path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { validateWorkflowDefinition, type WorkflowNode } from '@agent-harbor/sdk';
import {
  STEPS_ASSET,
  shippedGraphName,
  type FixedLoopMode,
} from '../loops/graph/implement-graph.js';
import {
  buildShippedFiles,
  HISTORY_FILE,
  readHistory,
  shippedDir,
} from '../loops/graph/shipped-graphs-build.js';
import {
  loadShippedGraph,
  revisionFileName,
  revisionProblems,
  type ShippedRevision,
} from '../loops/graph/shipped-graphs.js';

const AH_LIB = path.resolve(__dirname, '..');
const DIR = shippedDir(AH_LIB);

let previousLibDir: string | undefined;
beforeEach(() => {
  previousLibDir = process.env.AH_LIB_DIR;
  process.env.AH_LIB_DIR = AH_LIB;
});
afterEach(() => {
  if (previousLibDir === undefined) delete process.env.AH_LIB_DIR;
  else process.env.AH_LIB_DIR = previousLibDir;
});

function committed(name: string): string {
  return fs.readFileSync(path.join(DIR, name), 'utf8');
}

/** Every node of a definition, in preorder. */
function nodes(node: WorkflowNode): WorkflowNode[] {
  const out: WorkflowNode[] = [node];
  const n = node as unknown as Record<string, unknown>;
  for (const key of ['body', 'whenTrue', 'whenFalse']) {
    if (n[key]) out.push(...nodes(n[key] as WorkflowNode));
  }
  for (const key of ['steps', 'branches']) {
    for (const child of (n[key] as WorkflowNode[] | undefined) ?? []) out.push(...nodes(child));
  }
  return out;
}

function sessions(revision: ShippedRevision): Array<[string, string]> {
  return nodes(revision.definition.body)
    .filter(node => node.kind === 'session')
    .map(node => [node.id, (node as { role: string }).role]);
}

function byId(revision: ShippedRevision, id: string): Record<string, unknown> {
  const found = nodes(revision.definition.body).find(node => node.id === id);
  if (!found) throw new Error(`no node ${id}`);
  return found as unknown as Record<string, unknown>;
}

describe('the committed shipped graphs', () => {
  it('are exactly what the sources build', async () => {
    const { files } = await buildShippedFiles(AH_LIB, await readHistory(AH_LIB));
    const names = fs.readdirSync(DIR).sort();
    expect(names).toEqual(Object.keys(files).sort());
    for (const [name, content] of Object.entries(files)) {
      expect(committed(name), `${name} is stale: run \`just generate-shipped-graphs\``).toBe(
        content,
      );
    }
  });

  it('never let a published revision change its definition', async () => {
    const history = JSON.parse(committed(HISTORY_FILE)) as Record<string, string>;
    const tampered = Object.fromEntries(
      Object.keys(history).map(id => [id, 'sha256:' + '0'.repeat(64)]),
    );
    await expect(buildShippedFiles(AH_LIB, tampered)).rejects.toThrow(
      /was published as sha256:0+, but the sources now build .*bump SHIPPED_GRAPH_REVISION/,
    );
    for (const mode of ['rigid', 'smart'] as FixedLoopMode[]) {
      const revision = JSON.parse(committed(revisionFileName(mode))) as ShippedRevision;
      expect(history[`${revision.name}@${revision.revision}`]).toBe(revision.definitionDigest);
    }
  });

  it('load verified, and refuse a tampered definition or step script', () => {
    for (const mode of ['rigid', 'smart'] as FixedLoopMode[]) {
      const shipped = loadShippedGraph(mode);
      expect(shipped.revision.name).toBe(shippedGraphName(mode));
      expect(revisionProblems(mode, shipped.revision, shipped.assets)).toEqual([]);
      expect(
        validateWorkflowDefinition(shipped.revision.definition, {
          assets: new Map(Object.entries(shipped.assets)),
        }),
      ).toEqual([]);

      const edited = structuredClone(shipped.revision);
      edited.definition.description = 'something else';
      expect(revisionProblems(mode, edited, shipped.assets).join(' ')).toMatch(
        /records definition digest .* but its definition hashes to/,
      );
      const patched = { ...shipped.assets, [STEPS_ASSET]: `${shipped.assets[STEPS_ASSET]}\n// x` };
      expect(revisionProblems(mode, shipped.revision, patched).join(' ')).toMatch(
        /pins asset 'implement-steps.mjs' at .* but the shipped file hashes to/,
      );
      expect(revisionProblems(mode, shipped.revision, {}).join(' ')).toMatch(
        /not shipped beside it/,
      );
      expect(
        revisionProblems(
          mode === 'rigid' ? 'smart' : 'rigid',
          shipped.revision,
          shipped.assets,
        ).join(' '),
      ).toMatch(/names 'ah.implement/);
    }
  });
});

describe('the shipped graphs are the fixed loops', () => {
  const rigid = (): ShippedRevision => loadShippedGraph('rigid').revision;
  const smart = (): ShippedRevision => loadShippedGraph('smart').revision;

  it('run the phases in order, with the script loop’s roles', () => {
    expect(sessions(rigid())).toEqual([
      ['implement', 'implementation'],
      ['audit', 'coordinator'],
      ['reviewer', 'reviewer'],
      ['supervise', 'supervisor'],
    ]);
    // Smart adds exactly one decision agent: the Manager heartbeat.
    expect(sessions(smart())).toEqual([...sessions(rigid()), ['heartbeat', 'supervisor']]);
    const order = (byId(rigid(), 'iteration-body')['steps'] as WorkflowNode[]).map(n => n.id);
    expect(order).toEqual(['prepare', 'implement', 'audit', 'review', 'close']);
    const smartOrder = (byId(smart(), 'iteration-body')['steps'] as WorkflowNode[]).map(n => n.id);
    expect(smartOrder).toEqual([
      'prepare',
      'implement',
      'audit',
      'review',
      'close',
      'manager-check',
      'advance',
    ]);
  });

  it('review one reviewer at a time and work one milestone at a time', () => {
    for (const revision of [rigid(), smart()]) {
      expect(byId(revision, 'reviewers-in-turn')['maxConcurrency']).toBe(1);
      expect(byId(revision, 'campaign')['maxConcurrency']).toBe(1);
      expect(byId(revision, 'review')['maxIterations']).toBe(3);
      expect(byId(revision, 'review')['until']).toEqual({
        op: 'not',
        arg: { op: 'ref', path: 'decide.again' },
      });
    }
  });

  it('ask the Manager only after an iteration that did not close the milestone', () => {
    const check = byId(smart(), 'manager-check');
    expect(check['test']).toEqual({ op: 'not', arg: { op: 'ref', path: 'close.closed' } });
    expect(check['whenFalse']).toBeUndefined();
    const manager = (check['whenTrue'] as { steps: WorkflowNode[] }).steps.map(n => n.id);
    expect(manager).toEqual(['heartbeat-prompt', 'heartbeat']);
    expect(byId(smart(), 'iterations')['until']).toEqual({ op: 'ref', path: 'advance.done' });
    expect(byId(rigid(), 'iterations')['until']).toEqual({ op: 'ref', path: 'close.done' });
  });

  it('close a milestone only through the gate, and fail the campaign on one left open', () => {
    for (const revision of [rigid(), smart()]) {
      const finish = byId(revision, 'finish');
      expect((finish['input'] as Record<string, unknown>)['closed']).toEqual({
        op: 'ref',
        path: 'close.closed',
      });
      const steps = (byId(revision, 'milestone-run')['steps'] as WorkflowNode[]).map(n => n.id);
      expect(steps).toEqual(['start', 'iterations', 'finish']);
    }
  });
});

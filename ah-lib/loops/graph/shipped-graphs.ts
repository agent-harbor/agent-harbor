/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The shipped graph templates of `ah implement`, as VERSIONED documents
 * (`specs/Graph-Workflows.md` §"Loop modes and shipped graphs", milestone
 * GW5).
 *
 * Each mode's template is committed as a registry revision document — the
 * `WorkflowRevision` shape of the contract crate (`name`, `revision`,
 * `definitionDigest`, `definition`, `layout`, provenance) — beside the one
 * step script both modes pin by digest:
 *
 * ```text
 * ah-lib/workflows/graphs/implement/
 *   ah.implement.rigid.revision.json
 *   ah.implement.smart.revision.json
 *   implement-steps.mjs            (bundled from ../graph/implement-steps.ts)
 * ```
 *
 * A run executes exactly what was committed: {@link loadShippedGraph}
 * re-verifies the definition against its recorded digest and every asset
 * against the digest the definition pins before anything is started, and the
 * server re-validates both. A change to the loop is a NEW revision —
 * `just generate-shipped-graphs` rewrites these files and
 * `ah-lib/tests/shipped-graphs.test.ts` fails until it has been run and the
 * revision bumped.
 */

import { bytesDigest, canonicalWorkflowDefinition } from '@agent-harbor/sdk';
import type { WorkflowDefinition, WorkflowLayout } from '@agent-harbor/sdk';
import { readAhLibAsset } from '../utils.js';
import { STEPS_ASSET, shippedGraphName, type FixedLoopMode } from './implement-graph.js';

/** Where the implement templates live, under the ah-lib root. */
export const SHIPPED_IMPLEMENT_DIR = ['workflows', 'graphs', 'implement'] as const;

/** The registry contract version of a revision document. */
export const REVISION_CONTRACT_VERSION = 1;

/** A committed revision of a shipped graph (the contract crate's `WorkflowRevision`). */
export interface ShippedRevision {
  contractVersion: number;
  name: string;
  revision: string;
  definitionDigest: string;
  definition: WorkflowDefinition;
  layout: WorkflowLayout;
  publishedAt: string;
  publishedBy: string;
  provenance: { sourcePath: string };
}

/** A shipped graph ready to run: its revision and the bytes of its assets. */
export interface ShippedGraph {
  revision: ShippedRevision;
  /** Asset path → UTF-8 text, as a workflow-run request carries it. */
  assets: Record<string, string>;
}

/** The file a mode's revision document is committed as. */
export function revisionFileName(mode: FixedLoopMode): string {
  return `${shippedGraphName(mode)}.revision.json`;
}

/**
 * Check a revision document against itself and against the asset bytes it is
 * shipped with; returns what is wrong, or nothing.
 */
export function revisionProblems(
  mode: FixedLoopMode,
  revision: ShippedRevision,
  assets: Record<string, string>,
): string[] {
  const problems: string[] = [];
  if (revision.contractVersion !== REVISION_CONTRACT_VERSION) {
    problems.push(
      `contractVersion is ${revision.contractVersion}, not ${REVISION_CONTRACT_VERSION}`,
    );
  }
  if (revision.name !== shippedGraphName(mode)) {
    problems.push(`names '${revision.name}', not '${shippedGraphName(mode)}'`);
  }
  const { digest } = canonicalWorkflowDefinition(revision.definition);
  if (digest !== revision.definitionDigest) {
    problems.push(
      `records definition digest ${revision.definitionDigest} but its definition hashes to ${digest}`,
    );
  }
  for (const asset of revision.definition.assets ?? []) {
    const content = assets[asset.path];
    if (content === undefined) {
      problems.push(`pins asset '${asset.path}', which is not shipped beside it`);
    } else if (bytesDigest(content) !== asset.digest) {
      problems.push(
        `pins asset '${asset.path}' at ${asset.digest}, but the shipped file hashes to ` +
          bytesDigest(content),
      );
    }
  }
  return problems;
}

/**
 * Load and verify a mode's shipped graph from the ah-lib root (through the
 * same `--ah-lib` / overlay resolution every other ah-lib asset uses).
 *
 * Throws when the document is not what it says it is: a run must execute the
 * revision it names, or nothing.
 */
export function loadShippedGraph(mode: FixedLoopMode): ShippedGraph {
  const revision = JSON.parse(
    readAhLibAsset(...SHIPPED_IMPLEMENT_DIR, revisionFileName(mode)),
  ) as ShippedRevision;
  const assets: Record<string, string> = {};
  for (const asset of revision.definition.assets ?? []) {
    assets[asset.path] = readAhLibAsset(...SHIPPED_IMPLEMENT_DIR, asset.path);
  }
  const problems = revisionProblems(mode, revision, assets);
  if (problems.length > 0) {
    throw new Error(
      `the shipped ${mode} graph (${revisionFileName(mode)}) is not intact: ${problems.join('; ')}`,
    );
  }
  if (!(revision.definition.assets ?? []).some(asset => asset.path === STEPS_ASSET)) {
    throw new Error(`the shipped ${mode} graph does not pin its step script ${STEPS_ASSET}`);
  }
  return { revision, assets };
}

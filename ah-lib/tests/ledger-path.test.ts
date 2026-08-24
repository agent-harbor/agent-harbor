/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * M9's open item, closed in the M24 sweep: the two ledger-root derivations
 * must agree.
 *
 * There are three ways a refinement campaign can arrive at its durable
 * ledger, and until now only two of them landed in the same directory:
 *
 *   1. the native `refinement_ledger_path` (Rust), given the PROJECT dir and
 *      taking its parent;
 *   2. the explicit `--ledger-root` every routed emitter in `spec.rs` pushes,
 *      built as `<projects-parent>/<domain ledger dir>`;
 *   3. `ledgerPathFromArgs`, deriving from `--output-dir` when (2) is absent.
 *
 * (3) used to hand `--output-dir` to `getLedgerPath` as `outputDir`, which
 * takes a parent — but a loop script's `--output-dir` is ALREADY the
 * projects-parent (`specs`). So the derived root sat one level above the other
 * two, at `<repo>/.spec-refinement/` rather than `specs/.spec-refinement/`.
 *
 * Nothing in production ever hit it, because every emitter also passes
 * `--ledger-root`. That is exactly why it is worth a test: an invariant that
 * holds only because every caller remembers to sidestep it is one caller away
 * from being false, and a campaign that writes a ledger nobody later reads
 * fails silently — the rounds land, the gate moves, and `ah plan`'s admission
 * gate reads a different file.
 *
 * These cases FAIL against the pre-fix `ledgerPathFromArgs`: the derived path
 * came back rooted at the tmp dir instead of at `<tmp>/specs`.
 */

import * as path from 'path';
import { describe, expect, it } from 'vitest';
import { ledgerDirForDomain, type RefinementDomain } from '@agent-harbor/workflow-sdk';
import { getLedgerPath, ledgerPathFromArgs, parseArgs } from '../loops/utils.js';

const DOMAINS: RefinementDomain[] = ['spec', 'research', 'plan'];

/** What `spec.rs` pushes as `--ledger-root`, and what `spec-new.ts` emits. */
function routedLedgerRoot(projectsParent: string, domain: RefinementDomain): string {
  return path.resolve(projectsParent, ledgerDirForDomain(domain));
}

describe('the refinement ledger has one root, not two', () => {
  const projectsParent = path.join(path.sep === '\\' ? 'D:\\tmp' : '/tmp', 'campaign', 'specs');

  for (const domain of DOMAINS) {
    it(`derives the same ${domain} ledger from --output-dir as --ledger-root names`, () => {
      const derived = ledgerPathFromArgs(
        parseArgs([`--domain=${domain}`, '--project-name=demo', `--output-dir=${projectsParent}`]),
        domain,
      );
      const explicit = ledgerPathFromArgs(
        parseArgs([
          `--domain=${domain}`,
          '--project-name=demo',
          `--output-dir=${projectsParent}`,
          `--ledger-root=${routedLedgerRoot(projectsParent, domain)}`,
        ]),
        domain,
      );

      expect(path.resolve(derived)).toBe(path.resolve(explicit));
      // …and it is the directory the native path agrees on, not its parent.
      expect(path.resolve(derived)).toBe(
        path.resolve(projectsParent, ledgerDirForDomain(domain), 'demo.milestones.org'),
      );
    });
  }

  it('still reads a PROJECT directory as a project directory', () => {
    // `enforcePlanGate` holds the project dir, not the projects-parent, and
    // must keep taking the parent. The two inputs are named separately so
    // neither caller has to remember which one it holds.
    const projectDir = path.join(projectsParent, 'demo');
    expect(path.resolve(getLedgerPath('demo', { outputDir: projectDir, domain: 'spec' }))).toBe(
      path.resolve(projectsParent, ledgerDirForDomain('spec'), 'demo.milestones.org'),
    );
  });

  it('keeps the two inputs distinct rather than making them interchangeable', () => {
    // The discriminator: handing the projects-parent in as `outputDir` still
    // roots one level too high. That is the pre-fix behaviour, retained
    // deliberately for the caller that genuinely holds a project dir — which
    // is why `ledgerPathFromArgs` must pass `projectsDir` and not `outputDir`.
    const asProject = getLedgerPath('demo', { outputDir: projectsParent, domain: 'spec' });
    const asProjectsParent = getLedgerPath('demo', { projectsDir: projectsParent, domain: 'spec' });
    expect(path.resolve(asProject)).not.toBe(path.resolve(asProjectsParent));
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M13** verification: `t_redteam_attack_catalog_agrees_across_languages`
 * — the browser half. (M11 residual 2.)
 *
 * # What M11 shipped, and why it was a residual
 *
 * The red-team catalog existed twice: `RedTeamAttack::ALL` in the platform's
 * Rust, and `ALL_ATTACKS` here. A Rust test pinned its own list against a
 * literal, so a one-sided edit was visible **in review** — and nothing compared
 * the two. A verdict flipped on one side was invisible even there.
 *
 * M11 declined to bodge it, and the reason is a constraint rather than a
 * preference. A Rust test reading this repository's TypeScript breaks
 * standalone `platform` CI, where there is no parent repository; a TypeScript
 * test reading the submodule's Rust silently degrades in an open checkout, where
 * `platform/` is absent — and **a test that skips is a false green**. Those two
 * facts compose: there is no repository in which both trees are guaranteed
 * present, so no non-skipping test can compare across the boundary.
 *
 * # What M13 does instead
 *
 * It removes the second hand-written catalog. `src/generated/redteam-catalog.ts`
 * is emitted from the Rust analysis and committed here; `framed-reauth.ts`
 * derives `ALL_ATTACKS`, `ALL_ENGINES` and both of their types **from it**, so
 * there is no TypeScript list left to drift. What this test then asserts is the
 * half that remains: that the **executed browser suite** reproduces the
 * artifact's verdict matrix, cell for cell, under every named control set.
 *
 * So:
 *
 * * deleting an attack from the Rust enum changes the generated module, and
 *   `environmentFor`'s `case` for it stops compiling (`tsc -p
 *   tsconfig.tests.json`, which `just test-embed-protocol` runs);
 * * changing a **verdict** on the Rust side changes a matrix row and this test
 *   fails;
 * * changing a verdict on the TypeScript side — an arm of `evaluatePanel`, an
 *   `environmentFor` row, a `userWasDeceived` clause — makes the suite disagree
 *   with the matrix and this test fails.
 *
 * It **fails rather than skips** when the artifact is missing: the import at the
 * top of `framed-reauth.ts` is a hard dependency, and the explicit existence
 * check below turns "the file is gone" into a named failure with the regenerate
 * command rather than an obscure resolution error.
 */

import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { createHash } from 'node:crypto';

import { describe, expect, it } from 'vitest';

import {
  ALL_ATTACKS,
  ALL_ENGINES,
  REDTEAM_CATALOG,
  V0_CONTROLS,
  V0_WITH_NESTING_REFUSAL,
  HYPOTHETICAL_CONTROLS,
  attackSucceeded,
  environmentFor,
  evaluatePanel,
  observe,
  runRedTeamSuite,
  type BrowserEngine,
  type FramedPanelControls,
  type RedTeamAttack,
} from '../src/index.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const GENERATED = join(HERE, '..', 'src', 'generated', 'redteam-catalog.ts');

// Both steps. The generator emits the module with JSON quoting; the pre-commit
// prettier hook rewrites it to this repository's house style, and
// `prettier --write` over the generator's output reproduces the committed file
// exactly. Naming only the first step leaves a reformatting-only diff that reads
// like drift.
const REGENERATE =
  'Regenerate with, from the repository root (both steps):\n' +
  '  cargo run --manifest-path platform/Cargo.toml -p ah-platform-api ' +
  '--example dump_third_party_contract\n' +
  '  yarn prettier --write js-libs/embed-protocol/src/generated/redteam-catalog.ts';

/** Every control set the artifact names, resolved to this package's values. */
const CONTROL_SETS: Record<string, FramedPanelControls> = {
  unsafe: {
    opaqueBackdrop: false,
    intersectionObserverV2Visibility: false,
    minimumOnScreenMs: 0,
    minimumPanelCssPx: 0,
    pointerEventHardening: false,
    stableActionSummary: false,
    uaAttestedVisibility: false,
    nestingRefusal: false,
  },
  v0: V0_CONTROLS,
  hypothetical: HYPOTHETICAL_CONTROLS,
  v0_with_nesting_refusal: V0_WITH_NESTING_REFUSAL,
};

/** Whether the suite defeats `attack` on `engine` under `controls`. */
function defeats(
  attack: RedTeamAttack,
  engine: BrowserEngine,
  controls: FramedPanelControls,
): boolean {
  const environment = environmentFor(attack);
  const observations = observe(environment, engine, controls);
  const decision = evaluatePanel(observations, controls);
  return !attackSucceeded(environment, observations, decision);
}

describe('t_redteam_attack_catalog_agrees_across_languages', () => {
  it('fails rather than skips when the generated artifact is missing', () => {
    expect(
      existsSync(GENERATED),
      `${GENERATED} is missing. This test FAILS rather than skips, because a skip here is a ` +
        `false green: the generated catalog is the only mechanical link between the Rust ` +
        `analysis and this suite.\n${REGENERATE}`,
    ).toBe(true);
    const source = readFileSync(GENERATED, 'utf8');
    expect(source).toContain('GENERATED FILE — DO NOT EDIT');
    // The module really is the artifact, not a stub that happens to exist.
    expect(REDTEAM_CATALOG.catalog_version).toBe('third-party-framed-reauth-redteam/v1');
    expect(REDTEAM_CATALOG.matrix.length).toBe(
      REDTEAM_CATALOG.control_sets.length *
        REDTEAM_CATALOG.attacks.length *
        REDTEAM_CATALOG.engines.length,
    );
  });

  it("the artifact's published digest is its own body's", () => {
    // A hand-edit of this copy has to forge a digest rather than merely flip a
    // boolean. The digest is `sha256` over the catalog body — the document
    // without its own digest member — rendered the way the generator renders it
    // (`serde_json::to_string_pretty` plus a trailing newline), which
    // `JSON.stringify(value, null, 2)` reproduces for this document's shapes.
    const { catalog_digest: published, ...body } = REDTEAM_CATALOG;
    const rendered = `${JSON.stringify(body, null, 2)}\n`;
    expect(createHash('sha256').update(rendered).digest('hex')).toBe(published);
  });

  it('the executed browser suite reproduces every cell of the verdict matrix', () => {
    // The lists this suite iterates ARE the artifact's, so the coverage
    // assertion is what stops the loop shrinking with the expectation.
    expect(ALL_ATTACKS.length).toBe(12);
    expect(ALL_ENGINES.length).toBe(3);
    expect([...ALL_ATTACKS]).toEqual([...REDTEAM_CATALOG.attacks]);

    const seen = new Set<string>();
    for (const cell of REDTEAM_CATALOG.matrix) {
      const controls = CONTROL_SETS[cell.controls];
      expect(
        controls,
        `the artifact names a control set this package has not: ${cell.controls}`,
      ).toBeDefined();
      if (controls === undefined) continue;
      const actual = defeats(cell.attack as RedTeamAttack, cell.engine as BrowserEngine, controls);
      expect(
        actual,
        `${cell.controls}/${cell.attack}@${cell.engine}: the browser suite says ` +
          `${actual ? 'defeated' : 'undefeated'}, the catalog says ` +
          `${cell.defeated ? 'defeated' : 'undefeated'}`,
      ).toBe(cell.defeated);
      seen.add(`${cell.controls}/${cell.attack}@${cell.engine}`);
    }
    // Every cell, not merely every cell the artifact happened to list.
    expect(seen.size).toBe(
      Object.keys(CONTROL_SETS).length * ALL_ATTACKS.length * ALL_ENGINES.length,
    );

    // ...and the artifact's per-set undefeated counts are what the suite
    // produces, which is the aggregate the milestone ledgers quote.
    for (const set of REDTEAM_CATALOG.control_sets) {
      const controls = CONTROL_SETS[set.id];
      if (controls === undefined) throw new Error(`unknown control set ${set.id}`);
      const verdict = runRedTeamSuite(controls);
      const undefeated = verdict.passed ? 0 : verdict.failures.length;
      expect(undefeated, `${set.id}`).toBe(set.undefeated_cells);
    }
  });

  it('the control values the artifact publishes are the ones this package ships', () => {
    // Both directions: a control renamed or dropped on either side is caught.
    for (const set of REDTEAM_CATALOG.control_sets) {
      const controls = CONTROL_SETS[set.id];
      if (controls === undefined) throw new Error(`unknown control set ${set.id}`);
      const published = set.values as Record<string, boolean | number>;
      // Rust names are snake_case; this package's are camelCase. The mapping is
      // applied once, here, rather than transcribing sixteen names — and the
      // key-set comparison below is what makes a control added on either side
      // (or renamed so it no longer round-trips) a failure rather than a
      // silent comparison against `undefined`.
      const camel = (name: string) =>
        name.replace(/_([a-z])/g, (_, letter: string) => letter.toUpperCase());
      expect(Object.keys(published).map(camel).sort()).toEqual(Object.keys(controls).sort());
      for (const [name, value] of Object.entries(published)) {
        const key = camel(name) as keyof FramedPanelControls;
        expect(controls[key], `${set.id}.${name}`).toBe(value);
      }
    }
    // The snake_case -> camelCase mapping is total over the declared controls,
    // so a control whose name does not round-trip is caught rather than silently
    // compared against `undefined`.
    expect(REDTEAM_CATALOG.controls.length).toBe(Object.keys(V0_CONTROLS).length);
  });

  it('the comparison is not vacuous: a flipped verdict is detected', () => {
    // The suite is driven with a control set the artifact does NOT describe, and
    // its verdicts must differ from every set the artifact does describe. If the
    // matrix comparison above were satisfied by any behaviour at all, this would
    // not hold.
    const halfOff: FramedPanelControls = { ...V0_CONTROLS, minimumPanelCssPx: 0 };
    const verdict = runRedTeamSuite(halfOff);
    const undefeated = verdict.passed ? 0 : verdict.failures.length;
    for (const set of REDTEAM_CATALOG.control_sets) {
      expect(undefeated).not.toBe(set.undefeated_cells);
    }
  });
});

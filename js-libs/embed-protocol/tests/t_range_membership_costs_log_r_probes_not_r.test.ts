/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M27 unit 3**: the resource-axis cost instrument for the TypeScript
 * character screen.
 *
 * # Why this test exists
 *
 * M27 unit 2's census row `R01` degraded `inRanges`'s binary search to a linear
 * scan and the suite **did not notice** — 43.2 s against a 44.7 s baseline. The
 * verdict went down as CAUGHT only because a different assertion fired, which
 * left the resource axis with one discriminating row rather than two. A wall
 * clock cannot do this job: the whole-domain sweep normalizes, allocates and
 * builds strings for 33 820 code points, so a 160× cost difference in one inner
 * predicate is inside the noise of a loaded host.
 *
 * So the cost is measured as a **count**, by the instrument the module now
 * carries (`rangeProbeCount`). Deterministic, load-independent, and the bound is
 * shown to **separate** the two implementations rather than merely to hold: the
 * same input is run through a reference linear scan written here, and that
 * reference must **exceed** the bound the shipped function satisfies. A bound
 * both implementations satisfy is not a test.
 *
 * # The input has to be in a LATE range
 *
 * A linear scan finds an ASCII character in **one** probe, because
 * `U+0020..=U+007E` is the first range in both tables — fewer probes than binary
 * search needs. A bound checked on ASCII is therefore satisfied by the defect.
 * The discriminating inputs are the code points in the last ranges:
 * `U+29D98` (identifiers) and `U+E01EF` (strings).
 */

import { describe, expect, it } from 'vitest';

import {
  MANIFEST_IDENTIFIER_ALLOWED,
  MANIFEST_SCRIPT_RUNS,
  MANIFEST_STRING_ALLOWED,
} from '../src/generated/manifest-screen-tables.js';
import {
  identifierCharAdmitted,
  maxRangeProbes,
  rangeProbeCount,
  rangeTableIsSorted,
  resetRangeProbeCount,
  screenIdentifier,
  scriptDataOf,
  stringCharAdmitted,
} from '../src/manifest.js';

/**
 * A reference LINEAR scan over the same table — the implementation `R01`
 * mutated the shipped one into. It exists to show the bound discriminates.
 */
function linearScanProbes(ranges: readonly number[], codePoint: number): number {
  let probes = 0;
  for (let index = 0; index + 1 < ranges.length; index += 2) {
    probes += 1;
    const first = ranges[index] as number;
    const last = ranges[index + 1] as number;
    if (codePoint >= first && codePoint <= last) return probes;
  }
  return probes;
}

/** The code point in the LAST identifier range. */
const LATE_IDENTIFIER_CODE_POINT = 0x2_9d98;

/** The code point at the end of the LAST string range. */
const LATE_STRING_CODE_POINT = 0xe_01ef;

/** Probes spent on one call, measured in isolation. */
function probesFor(call: () => void): number {
  resetRangeProbeCount();
  call();
  return rangeProbeCount();
}

describe('t_range_membership_costs_log_r_probes_not_r', () => {
  /**
   * The instrument itself, before any verdict rests on it: a known-present
   * POSITIVE (a call that must spend probes) and a known-absent NEGATIVE (no
   * call, no probes). A counter that always returns zero would satisfy every
   * bound below.
   */
  it('the probe counter is calibrated in both directions', () => {
    expect(probesFor(() => {})).toBe(0);
    const probes = probesFor(() => identifierCharAdmitted(LATE_IDENTIFIER_CODE_POINT));
    expect(probes).toBeGreaterThan(0);
    // And it RESETS, so one measurement does not leak into the next.
    expect(probesFor(() => identifierCharAdmitted(LATE_IDENTIFIER_CODE_POINT))).toBe(probes);
  });

  /**
   * The premise the binary search rests on. A binary search over an unsorted
   * table silently answers "no", and the probe bound would still hold — so the
   * sortedness has to be asserted beside the cost, not inferred from it.
   */
  it('both tables are sorted and disjoint, which is what makes log r probes correct', () => {
    const identifier = rangeTableIsSorted(MANIFEST_IDENTIFIER_ALLOWED);
    const string = rangeTableIsSorted(MANIFEST_STRING_ALLOWED);
    expect(identifier.sorted).toBe(true);
    expect(string.sorted).toBe(true);
    // DERIVED range counts, then the independently transcribed bare literals
    // AFTER them, so the derivation cannot shadow the transcription.
    expect(identifier.ranges).toBe(MANIFEST_IDENTIFIER_ALLOWED.length / 2);
    expect(string.ranges).toBe(MANIFEST_STRING_ALLOWED.length / 2);
    expect(identifier.ranges).toBe(1608);
    expect(string.ranges).toBe(741);
    // The BOUND itself, transcribed independently of the derivation that
    // computes it: `floor(log2(1608)) + 1 = 11` and `floor(log2(741)) + 1 = 10`,
    // computed by hand. Without this pair `maxRangeProbes` could be loosened to
    // `+ 2` and every assertion below would still hold — which this unit's
    // prediction exercise found before the census ran.
    expect(maxRangeProbes(MANIFEST_IDENTIFIER_ALLOWED)).toBe(11);
    expect(maxRangeProbes(MANIFEST_STRING_ALLOWED)).toBe(10);
  });

  /**
   * One character in a late range costs `O(log r)` probes, not `O(r)`.
   *
   * Both controls per bound: the DERIVED `maxRangeProbes`, then the
   * independently transcribed bare literals — `floor(log2(1608)) + 1 = 11` and
   * `floor(log2(741)) + 1 = 10`, computed by hand — placed after it.
   */
  it('one late-range character costs log r probes on both tables', () => {
    const identifierProbes = probesFor(() => identifierCharAdmitted(LATE_IDENTIFIER_CODE_POINT));
    const stringProbes = probesFor(() => stringCharAdmitted(LATE_STRING_CODE_POINT));

    // The derived controls.
    expect(identifierProbes).toBeLessThanOrEqual(maxRangeProbes(MANIFEST_IDENTIFIER_ALLOWED));
    expect(stringProbes).toBeLessThanOrEqual(maxRangeProbes(MANIFEST_STRING_ALLOWED));
    // The independently transcribed bare literals, AFTER the derived ones.
    expect(identifierProbes).toBeLessThanOrEqual(11);
    expect(stringProbes).toBeLessThanOrEqual(10);

    // And the bound SEPARATES: the linear scan the census mutated this into
    // spends far more than the bound on the same input. Without this the
    // assertions above are consistent with both implementations.
    const identifierLinear = linearScanProbes(
      MANIFEST_IDENTIFIER_ALLOWED,
      LATE_IDENTIFIER_CODE_POINT,
    );
    const stringLinear = linearScanProbes(MANIFEST_STRING_ALLOWED, LATE_STRING_CODE_POINT);
    expect(identifierLinear).toBeGreaterThan(11);
    expect(stringLinear).toBeGreaterThan(10);
    // The factor, stated as a measurement rather than a property: these are
    // counts over committed tables, so they are exact and reproducible.
    expect(identifierLinear).toBe(1608);
    expect(stringLinear).toBe(741);
  });

  /**
   * The module's SECOND binary search, over the script-run table.
   *
   * `identifierScripts` calls `scriptDataOf` once per character, so a linear
   * scan there is the same exposure one table over — and the first draft of the
   * probe counter instrumented only `inRanges`. The gap was found by this unit's
   * row generator refusing a row whose replacement text already existed in the
   * file: the duplicate WAS the uninstrumented loop.
   */
  it('the script-run lookup is counted too, and also costs log n probes', () => {
    const runs = MANIFEST_SCRIPT_RUNS.length;
    const probes = probesFor(() => scriptDataOf(LATE_IDENTIFIER_CODE_POINT));
    // POSITIVE: it spends probes at all, which is what a missing `rangeProbes +=
    // 1` in this loop would have made 0 while every other assertion held.
    expect(probes).toBeGreaterThan(0);
    // The derived control: `floor(log2(runs)) + 1`.
    expect(probes).toBeLessThanOrEqual(Math.floor(Math.log2(runs)) + 1);
    // The independently transcribed bare literals, AFTER the derived control.
    expect(runs).toBe(1632);
    expect(probes).toBeLessThanOrEqual(11);
    // And the separation: a linear scan over the run table would spend far more.
    expect(runs).toBeGreaterThan(11 * 10);
  });

  /**
   * Through the PUBLIC entry point, which is where the exposure is.
   *
   * `screenIdentifier` is what a manifest's tool names reach. A 64-character
   * identifier of late-range characters must stay inside `64 * (log r + 1)`
   * probes — the `+1` is the string-table pass every identifier character also
   * takes, because `screenIdentifier` checks both admissions.
   */
  it('a whole identifier screens in O(n log r) probes through the public entry point', () => {
    const name = String.fromCodePoint(LATE_IDENTIFIER_CODE_POINT).repeat(64);
    expect([...name].length).toBe(64);

    const probes = probesFor(() => screenIdentifier(name));

    // DERIVED: at most one identifier-table and one string-table lookup per
    // character.
    const derivedCeiling =
      64 * (maxRangeProbes(MANIFEST_IDENTIFIER_ALLOWED) + maxRangeProbes(MANIFEST_STRING_ALLOWED));
    expect(probes).toBeLessThanOrEqual(derivedCeiling);
    // The independently transcribed bare literal, AFTER the derived control:
    // 64 * (11 + 10) = 1344.
    expect(probes).toBeLessThanOrEqual(1344);

    // The separation, again at the entry point: a linear scan over the
    // identifier table alone would spend 64 * 1608 = 102 912 probes.
    expect(64 * linearScanProbes(MANIFEST_IDENTIFIER_ALLOWED, LATE_IDENTIFIER_CODE_POINT)).toBe(
      102_912,
    );
    expect(102_912).toBeGreaterThan(1344);
  });
});

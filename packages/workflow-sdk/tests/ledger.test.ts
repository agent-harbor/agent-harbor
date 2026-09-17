/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import * as fs from 'fs';
import * as path from 'path';
import { fileURLToPath } from 'url';
import { describe, expect, it } from 'vitest';
import {
  bundleMatchesGlob,
  convergenceSignals,
  ledgerDirForDomain,
  ledgerFullyConverged,
  MIN_CLEAN_INDEPENDENT_REVIEWERS,
  MIN_ROUNDS_WITH_FINDINGS,
  MIN_SURVIVED_RE_REVIEWS,
  parseRefinementLedger,
  pendingSubsystems,
  type RefinementDomain,
  renderLedgerStatus,
  subsystemHasConverged,
} from '../src/ledger.js';

/** A ledger round block in the exact shape `ah spec refine` writes. */
function round(
  n: number,
  opts: {
    reviewers?: string;
    mustFix?: number;
    contradictions?: number;
    frame?: number;
    since?: number;
    verdict?: string;
  } = {},
): string {
  return `**** Round ${n}
     :PROPERTIES:
     :reviewers: ${opts.reviewers ?? 'chatgpt:security, gemini:sre'}
     :new_must_fix_count: ${opts.mustFix ?? 0}
     :contradictions_introduced: ${opts.contradictions ?? 0}
     :frame_challenge_open_count: ${opts.frame ?? 0}
     :rounds_since_new_must_fix: ${opts.since ?? n}
     :consolidation_passes: 1
     :convergence_verdict: ${opts.verdict ?? 'pending'}
     :checkpoint_commit: none
     :END:

     Accepted finding summaries:
     - none
`;
}

function ledgerWith(rounds: string[], status = 'in_progress'): string {
  return `#+TITLE: Spec Refinement Ledger

* Milestones

** M1: agentharborfs
   :PROPERTIES:
   :status: ${status}
   :subsystem: agentharborfs
   :latest_round: ${rounds.length}
   :END:

*** Deliverables
    - [ ] Reach convergence for subsystem \`agentharborfs\`

${rounds.join('\n')}
*** Outstanding Tasks
    - [ ] Continue refinement rounds
`;
}

describe('ledgerDirForDomain', () => {
  it('maps each domain to its ledger directory', () => {
    expect(ledgerDirForDomain('spec')).toBe('.spec-refinement');
    expect(ledgerDirForDomain('research')).toBe('.feature-discovery');
    expect(ledgerDirForDomain('plan')).toBe('.plan-refinement');
  });
});

describe('parseRefinementLedger', () => {
  it('reads subsystems and their round history', () => {
    const ledger = parseRefinementLedger(ledgerWith([round(1, { mustFix: 3 }), round(2)]));
    expect(ledger.subsystems).toHaveLength(1);
    const [subsystem] = ledger.subsystems;
    expect(subsystem.milestoneId).toBe('M1');
    expect(subsystem.bundleName).toBe('agentharborfs');
    expect(subsystem.status).toBe('in_progress');
    expect(subsystem.rounds.map(r => r.roundNumber)).toEqual([1, 2]);
    expect(subsystem.rounds[0].newMustFixCount).toBe(3);
    expect(subsystem.rounds[1].reviewers).toEqual(['chatgpt:security', 'gemini:sre']);
  });

  it('treats a `none` reviewer list as no reviewers', () => {
    const ledger = parseRefinementLedger(ledgerWith([round(1, { reviewers: 'none' })]));
    expect(ledger.subsystems[0].rounds[0].reviewers).toEqual([]);
  });

  it('returns no subsystems for an empty ledger', () => {
    expect(parseRefinementLedger('#+TITLE: empty\n').subsystems).toEqual([]);
  });

  it('drops a milestone that names no subsystem', () => {
    // Every ledger opens with the bootstrap milestone `ah spec refine` writes.
    // It tracks no subsystem, so it must not appear as one: it would show as a
    // permanently-unconverged row and the loops would ask `ah bundle` for a
    // bundle called "Initial refinement bootstrap".
    const bootstrapOnly = `* Milestones

** M0: Initial refinement bootstrap
:PROPERTIES:
:status: in_progress
:END:

*** Deliverables
- [ ] Run the first refinement round
`;
    expect(parseRefinementLedger(bootstrapOnly).subsystems).toEqual([]);
    expect(ledgerFullyConverged(parseRefinementLedger(bootstrapOnly))).toBe(false);

    // A tracked subsystem AFTER the bootstrap milestone still parses.
    const withBoth = `${bootstrapOnly}\n${ledgerWith([round(1)])}`;
    expect(parseRefinementLedger(withBoth).subsystems.map(s => s.bundleName)).toEqual([
      'agentharborfs',
    ]);
  });
});

describe('the convergence gate', () => {
  it('requires two clean rounds from two distinct reviewers', () => {
    // Round 1 finds something; rounds 2 and 3 are the clean re-reviews. The
    // productive round is what clause 5 asks for — see the inertness suite
    // below for what this ledger does without it.
    const twoClean = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 2 }), round(2), round(3)]),
    );
    expect(subsystemHasConverged(twoClean.subsystems[0])).toBe(true);
    expect(ledgerFullyConverged(twoClean)).toBe(true);
  });

  it('refuses a single clean round', () => {
    const oneClean = parseRefinementLedger(ledgerWith([round(1, { mustFix: 2 }), round(2)]));
    expect(subsystemHasConverged(oneClean.subsystems[0])).toBe(false);
  });

  it('refuses a single reviewer even after clean rounds', () => {
    const solo = parseRefinementLedger(
      ledgerWith([
        round(1, { mustFix: 2 }),
        round(2, { reviewers: 'chatgpt' }),
        round(3, { reviewers: 'chatgpt' }),
      ]),
    );
    expect(subsystemHasConverged(solo.subsystems[0])).toBe(false);
  });

  it('refuses a round that introduced a contradiction', () => {
    const regressed = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 2 }), round(2), round(3), round(4, { contradictions: 1 })]),
    );
    expect(subsystemHasConverged(regressed.subsystems[0])).toBe(false);
  });

  it('refuses while the frame-challenge lens is non-empty', () => {
    const framed = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 2 }), round(2), round(3, { frame: 1 })]),
    );
    expect(subsystemHasConverged(framed.subsystems[0])).toBe(false);
  });

  it('resets the survived-re-review streak when a round finds something', () => {
    const reset = parseRefinementLedger(ledgerWith([round(1), round(2), round(3, { mustFix: 1 })]));
    expect(convergenceSignals(reset.subsystems[0])).toEqual({
      cleanIndependentReviewers: 0,
      contradictionsIntroduced: 0,
      frameChallengeOpenCount: 0,
      survivedReReviews: 0,
      // The one signal a dirty round INCREASES: round 3 found something, so
      // this history has shown that its pipeline can produce a finding even
      // though it has not yet shown the finding stayed fixed.
      roundsWithFindings: 1,
    });
  });

  // A round whose reviewers could not be read records no findings, because
  // there were none to record — and the loops record only the reviewers whose
  // verdicts they COULD read. If "no findings" alone counted as a survived
  // re-review, silence would accumulate into a convergence claim one round at a
  // time: the M15 bug, slowed down rather than fixed.
  it('does not count a round below the reviewer floor as a survived re-review', () => {
    const oneReadable = parseRefinementLedger(
      ledgerWith([
        round(1, { mustFix: 2 }),
        round(2, { reviewers: 'chatgpt:security' }),
        round(3, { reviewers: 'chatgpt:security' }),
        round(4),
      ]),
    );
    // The LATEST round has two clean reviewers, so it is eligible itself — but
    // the two rounds behind it each recorded only one, so the streak is 1.
    expect(convergenceSignals(oneReadable.subsystems[0])).toEqual({
      cleanIndependentReviewers: 2,
      contradictionsIntroduced: 0,
      frameChallengeOpenCount: 0,
      survivedReReviews: 1,
      roundsWithFindings: 1,
    });
    expect(subsystemHasConverged(oneReadable.subsystems[0])).toBe(false);

    // The same four rounds with both reviewers read throughout DO converge, so
    // the assertion above is about the reviewer count and not about the gate
    // simply never passing.
    const allReadable = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 2 }), round(2), round(3), round(4)]),
    );
    expect(convergenceSignals(allReadable.subsystems[0])?.survivedReReviews).toBe(3);
    expect(subsystemHasConverged(allReadable.subsystems[0])).toBe(true);
  });

  // =======================================================================
  // Clause 5 — the inertness floor.
  //
  // Every OTHER gate condition reads the clean end of a round, so all of them
  // together are cleared most comfortably by a campaign that found nothing,
  // applied nothing and committed nothing. The tests below are written against
  // the shape six end-to-end refinement runs were actually producing: reviewers
  // dispatched and read, triage accepting nothing, `:checkpoint_commit: none`
  // on every round, and `:status: completed` at the end of it.
  // =======================================================================

  it('refuses a campaign in which no round ever found anything', () => {
    // Four full clean rounds — one MORE than the converging control below, and
    // cleaner on every signal but the fifth.
    const inert = parseRefinementLedger(ledgerWith([round(1), round(2), round(3), round(4)]));
    const signals = convergenceSignals(inert.subsystems[0]);

    // The first four conditions are not merely met, they are met with room to
    // spare. Asserting them is what makes the refusal attributable: a gate that
    // refused because it had miscounted reviewers or the streak would fail here
    // rather than pass this test for the wrong reason.
    expect(signals?.cleanIndependentReviewers).toBeGreaterThanOrEqual(
      MIN_CLEAN_INDEPENDENT_REVIEWERS,
    );
    expect(signals?.contradictionsIntroduced).toBe(0);
    expect(signals?.frameChallengeOpenCount).toBe(0);
    expect(signals?.survivedReReviews).toBeGreaterThan(MIN_SURVIVED_RE_REVIEWS);
    // …and the fifth is the only one that is not.
    expect(signals?.roundsWithFindings).toBe(0);
    expect(subsystemHasConverged(inert.subsystems[0])).toBe(false);
    expect(ledgerFullyConverged(inert)).toBe(false);
  });

  it('converges once a single round in the history found something', () => {
    // The CONTROL, and the minimal difference: the SAME four rounds with one
    // must-fix finding recorded in the first. Without this the test above would
    // also pass against a gate that never converges anything.
    const productive = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 1 }), round(2), round(3), round(4)]),
    );
    expect(convergenceSignals(productive.subsystems[0])?.roundsWithFindings).toBe(1);
    expect(subsystemHasConverged(productive.subsystems[0])).toBe(true);
  });

  it('counts the whole history, not the streak behind the latest round', () => {
    // The finding is in the OLDEST round and the streak that follows it is
    // longer than the survived-re-review floor, so a gate that had implemented
    // clause 5 by looking only as far back as the streak does — or only at the
    // last few rounds — would still refuse this. Convergence asks whether the
    // pipeline has EVER produced a finding, not whether it produced one
    // recently, and "recently" is the reading that quietly re-opens the hole.
    const longTail = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 4 }), round(2), round(3), round(4), round(5), round(6)]),
    );
    const signals = convergenceSignals(longTail.subsystems[0]);
    expect(signals?.roundsWithFindings).toBe(1);
    expect(signals?.survivedReReviews).toBe(5);
    expect(subsystemHasConverged(longTail.subsystems[0])).toBe(true);
  });

  it('treats a ledger with no rounds and no subsystems as unconverged', () => {
    expect(ledgerFullyConverged(parseRefinementLedger('#+TITLE: x\n'))).toBe(false);
    const noRounds = parseRefinementLedger(ledgerWith([]));
    expect(subsystemHasConverged(noRounds.subsystems[0])).toBe(false);
    expect(pendingSubsystems(noRounds)).toHaveLength(1);
  });
});

describe('renderLedgerStatus', () => {
  it('uses the domain column vocabulary and reports the gate verdict', () => {
    // A converging history: one productive round, then two clean re-reviews.
    const ledger = parseRefinementLedger(
      ledgerWith([round(1, { mustFix: 2 }), round(2), round(3)]),
    );
    const spec = renderLedgerStatus('/tmp/l.org', ledger, 'spec');
    // The header names the ledger the dashboard actually read: an operator
    // reading a stale or unexpected file has no other way to notice.
    expect(spec).toContain('Refinement ledger: /tmp/l.org');
    // `converged` while every recorded round says `pending`: the GATE's verdict,
    // not the last round's claim about itself.
    expect(spec).toContain('converged');

    // All THREE column labels per domain, not just the first. The vocabulary is
    // one mapping (`ledgerVocabulary`), and a domain that got its must-fix
    // column right while still reading in another domain's completeness
    // vocabulary is the drift these labels exist to prevent.
    const vocabulary: Record<RefinementDomain, string[]> = {
      spec: ['NewMustFix', 'RoundsSinceNewMustFix', 'Convergence'],
      research: ['FeaturesAdded', 'RoundsSinceNewFeature', 'Completeness'],
      plan: ['CoherenceGaps', 'RoundsSinceNewGap', 'Coherence'],
    };
    for (const [domain, columns] of Object.entries(vocabulary) as [RefinementDomain, string[]][]) {
      const rendered = renderLedgerStatus('/tmp/l.org', ledger, domain);
      for (const column of columns) expect(rendered).toContain(column);
    }
  });

  // A dashboard row is a mapping, and every mapping can be wired up wrong while
  // still producing a plausible-looking table: the right numbers under the wrong
  // labels, or a table that has quietly stopped saying WHICH milestone each row
  // is. The column HEADERS are checked above; this checks the row beneath them.
  //
  // Both halves are probes, not restatements of the code. Deleting the
  // `milestoneId`/`status` cells from `renderLedgerStatus`, or transposing the
  // must-fix and rounds-since cells, leaves the rest of this suite — and the
  // ah-lib suite — entirely green.
  it('carries each subsystem identity and each signal into its own column', () => {
    const ledger = parseRefinementLedger(
      `#+TITLE: Spec Refinement Ledger

* Milestones

** M1: agentharborfs
   :PROPERTIES:
   :status: in_progress
   :subsystem: agentharborfs
   :latest_round: 1
   :END:

${round(1, { mustFix: 1, since: 0, verdict: 'needs_changes' })}
** M2: storage
   :PROPERTIES:
   :status: completed
   :subsystem: storage
   :latest_round: 3
   :END:

${[round(1, { mustFix: 2 }), round(2), round(3)].join('\n')}`,
    );
    const rendered = renderLedgerStatus('/tmp/l.org', ledger, 'spec');

    // ID, Status, Subsystem, NewMustFix, Contradictions, RoundsSinceNewMustFix,
    // Convergence — in that order, with this subsystem's own values. The row
    // still under the gate reports the LAST ROUND's verdict verbatim.
    expect(rendered).toMatch(/^M1\s+in_progress\s+agentharborfs\s+1\s+0\s+0\s+needs_changes$/m);
    // …and the row the gate passes reports `converged` even though its latest
    // round recorded `pending`, which is the whole reason this dashboard reads
    // the gate rather than the ledger's self-report.
    expect(rendered).toMatch(/^M2\s+completed\s+storage\s+0\s+0\s+3\s+converged$/m);
  });

  it('shows a subsystem with no rounds as unmeasured, not as clean', () => {
    // `0` in the must-fix column would read as "we looked and found nothing" —
    // the opposite of "nothing has been measured yet", and the difference the
    // convergence gate turns on.
    const rendered = renderLedgerStatus(
      '/tmp/l.org',
      parseRefinementLedger(ledgerWith([])),
      'spec',
    );
    expect(rendered).toMatch(/agentharborfs\s+-\s+-\s+-\s+pending/);
  });

  it('narrows the table to the subsystems a selector names', () => {
    const ledger = parseRefinementLedger(
      `${ledgerWith([round(1)])}\n** M2: storage\n   :PROPERTIES:\n   :status: in_progress\n   :subsystem: storage\n   :END:\n`,
    );
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'spec')).toContain('storage');
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'spec', 'agentharborfs')).not.toContain(
      'storage',
    );
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'spec', '*')).toContain('storage');
  });
});

describe('bundleMatchesGlob', () => {
  it('matches an exact name, a `*` wildcard, and nothing else', () => {
    expect(bundleMatchesGlob('agentharborfs', 'agentharborfs')).toBe(true);
    expect(bundleMatchesGlob('agentharborfs', 'agentharborfs-core')).toBe(false);
    expect(bundleMatchesGlob('*', 'anything')).toBe(true);
    expect(bundleMatchesGlob('agent*', 'agentharborfs')).toBe(true);
    expect(bundleMatchesGlob('*fs', 'agentharborfs')).toBe(true);
    expect(bundleMatchesGlob('agent*core', 'agentharborfs-core')).toBe(true);
    expect(bundleMatchesGlob('agent*core', 'storage')).toBe(false);
  });
});

// =========================================================================
// M21 — ONE convergence gate
//
// This gate and the NATIVE gate (`crates/ah-cli/src/spec.rs`) sit over ONE
// ledger, and the native one is the one that WRITES `:status: completed`. A
// campaign declared done by the looser of the two is the failure M15 existed
// to prevent, so the two are pinned to a single fixture rather than to two
// copies of the same expectations.
// =========================================================================

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');

interface ParityRound {
  reviewers: string[];
  newMustFixCount: number;
  contradictionsIntroduced: number;
  frameChallengeOpenCount: number;
}

interface ParityCase {
  name: string;
  rounds: ParityRound[];
  expectConverged: boolean;
}

function parityCases(): ParityCase[] {
  const fixture = path.join(repoRoot, 'tests/fixtures/convergence-gate-parity.json');
  return (JSON.parse(fs.readFileSync(fixture, 'utf8')) as { cases: ParityCase[] }).cases;
}

/** Render a fixture case into the org shape `ah spec record-round` writes. */
function ledgerForCase(testCase: ParityCase): string {
  return ledgerWith(
    testCase.rounds.map((entry, index) =>
      round(index + 1, {
        reviewers: entry.reviewers.length > 0 ? entry.reviewers.join(', ') : 'none',
        mustFix: entry.newMustFixCount,
        contradictions: entry.contradictionsIntroduced,
        frame: entry.frameChallengeOpenCount,
      }),
    ),
  );
}

describe('the convergence gate agrees with the native gate', () => {
  it.each(parityCases())('$name', (testCase: ParityCase) => {
    const ledger = parseRefinementLedger(ledgerForCase(testCase));
    expect(subsystemHasConverged(ledger.subsystems[0])).toBe(testCase.expectConverged);
  });

  it('carries the PROBE case that opened M21', () => {
    // Rounds of (1, 1, 2) readable reviewers, behind a productive seed round.
    // Named explicitly so the fixture cannot lose the case that motivated the
    // milestone without this failing. The match is on the TAIL rather than the
    // whole sequence because the seed round exists only to satisfy clause 5 —
    // what M21 measured is the (1, 1, 2) streak.
    const probe = parityCases().find(entry =>
      entry.rounds
        .map(r => r.reviewers.length)
        .join(',')
        .endsWith('1,1,2'),
    );
    expect(probe, 'the parity fixture must keep the (1, 1, 2) PROBE case').toBeDefined();
    expect(probe!.expectConverged).toBe(false);
    // …and it must still be decided by the STREAK. A seed round that lost its
    // finding would make this case refuse for clause 5 instead, and M21's
    // regression protection would survive the deletion of the rule it pins.
    expect(
      probe!.rounds.some(entry => entry.newMustFixCount > 0),
      'the PROBE case must satisfy clause 5, so it is refused by the streak alone',
    ).toBe(true);
  });

  it('carries the INERT case: reviewed every round, found nothing ever', () => {
    // The case for clause 5, pinned by identity rather than by count so it
    // cannot be dropped from the fixture silently. Its defining property is
    // that it is refused for exactly ONE reason: every round has a full
    // readable roster, no contradiction and no open frame challenge, so the
    // first four gate conditions are all satisfied.
    const inert = parityCases().find(
      entry =>
        entry.rounds.length > MIN_SURVIVED_RE_REVIEWS &&
        entry.rounds.every(
          round =>
            round.newMustFixCount === 0 &&
            new Set(round.reviewers).size >= MIN_CLEAN_INDEPENDENT_REVIEWERS &&
            round.contradictionsIntroduced === 0 &&
            round.frameChallengeOpenCount === 0,
        ),
    );
    expect(
      inert,
      'the parity fixture must keep a case whose every round was read and found nothing',
    ).toBeDefined();
    expect(inert!.expectConverged).toBe(false);
  });
});

describe('the reviewer floor has one home', () => {
  /**
   * The floor this gate ENFORCES is the floor the shared module DEFINES.
   *
   * `MIN_CLEAN_INDEPENDENT_REVIEWERS` is imported, not written here: it comes
   * from `src/generated/convergence.ts`, which is rendered from
   * `crates/ah-domain-types/src/convergence.rs` and pinned by the Rust test
   * `generated_typescript_is_in_sync`. Probing the gate's BEHAVIOUR rather than
   * comparing constants is what makes this move with the floor — a gate holding
   * its own literal would pass a constant comparison.
   */
  const accepts = (rounds: number, reviewersPerRound: number): boolean => {
    const reviewers = Array.from({ length: reviewersPerRound }, (_, i) => `mock:reviewer-${i}`);
    const ledger = parseRefinementLedger(
      ledgerWith([
        // A leading productive round, so clause 5 is satisfied for every probe
        // and the measurement below reads the floor it names. Without it
        // `accepts` returns false for every input and both probes would report
        // "no reviewer count / no streak length ever clears the gate" — the
        // wrong diagnosis, from the right refusal.
        round(1, { reviewers: 'mock:seed-a, mock:seed-b', mustFix: 1 }),
        ...Array.from({ length: rounds }, (_, index) =>
          round(index + 2, {
            reviewers: reviewers.length > 0 ? reviewers.join(', ') : 'none',
            mustFix: 0,
          }),
        ),
      ]),
    );
    return subsystemHasConverged(ledger.subsystems[0]);
  };

  it('enforces the shared reviewer floor, not a local literal', () => {
    let measured: number | undefined;
    for (let clean = 0; clean < 8; clean++) {
      if (accepts(MIN_SURVIVED_RE_REVIEWS, clean)) {
        measured = clean;
        break;
      }
    }
    expect(measured).toBe(MIN_CLEAN_INDEPENDENT_REVIEWERS);
  });

  it('enforces the shared survived-re-review floor', () => {
    let measured: number | undefined;
    for (let rounds = 0; rounds < 8; rounds++) {
      if (accepts(rounds, MIN_CLEAN_INDEPENDENT_REVIEWERS)) {
        measured = rounds;
        break;
      }
    }
    expect(measured).toBe(MIN_SURVIVED_RE_REVIEWS);
  });

  it('enforces the shared findings-history floor', () => {
    // Measured the same behavioural way as its two siblings: build histories
    // with 0, 1, 2, … productive rounds behind a converging clean streak and
    // find the smallest count the gate accepts.
    const acceptsWithFindings = (productiveRounds: number): boolean => {
      const reviewers = Array.from(
        { length: MIN_CLEAN_INDEPENDENT_REVIEWERS },
        (_, i) => `mock:reviewer-${i}`,
      ).join(', ');
      const ledger = parseRefinementLedger(
        ledgerWith([
          ...Array.from({ length: productiveRounds }, (_, index) =>
            round(index + 1, { reviewers, mustFix: 1 }),
          ),
          ...Array.from({ length: MIN_SURVIVED_RE_REVIEWS }, (_, index) =>
            round(productiveRounds + index + 1, { reviewers, mustFix: 0 }),
          ),
        ]),
      );
      return subsystemHasConverged(ledger.subsystems[0]);
    };

    let measured: number | undefined;
    for (let productive = 0; productive < 8; productive++) {
      if (acceptsWithFindings(productive)) {
        measured = productive;
        break;
      }
    }
    expect(measured).toBe(MIN_ROUNDS_WITH_FINDINGS);
  });

  it('reads the floor from the generated view of the Rust home', async () => {
    // Not a constant comparison for its own sake: it asserts the IMPORT PATH.
    // If someone re-declares the floor in `ledger.ts`, the generated module
    // stops being consulted and the three gates can drift again.
    const generated = await import('../src/generated/convergence.js');
    expect(MIN_CLEAN_INDEPENDENT_REVIEWERS).toBe(generated.MIN_CLEAN_INDEPENDENT_REVIEWERS);
    expect(MIN_SURVIVED_RE_REVIEWS).toBe(generated.MIN_SURVIVED_RE_REVIEWS);
    expect(MIN_ROUNDS_WITH_FINDINGS).toBe(generated.MIN_ROUNDS_WITH_FINDINGS);
    const source = fs.readFileSync(
      path.join(repoRoot, 'packages/workflow-sdk/src/ledger.ts'),
      'utf8',
    );
    expect(
      /export\s+const\s+MIN_CLEAN_INDEPENDENT_REVIEWERS\s*=\s*\d/.test(source),
      'ledger.ts must consume the generated floor, never restate it',
    ).toBe(false);
    expect(
      /export\s+const\s+MIN_ROUNDS_WITH_FINDINGS\s*=\s*\d/.test(source),
      'the inertness floor is defined in the Rust home, not restated here',
    ).toBe(false);
  });
});

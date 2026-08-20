/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import {
  bundleMatchesGlob,
  convergenceSignals,
  ledgerDirForDomain,
  ledgerFullyConverged,
  parseRefinementLedger,
  pendingSubsystems,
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
     :convergence_verdict: pending
     :checkpoint_commit: none
     :END:

     Accepted finding summaries:
     - none
`;
}

function ledgerWith(rounds: string[], status = 'in_progress'): string {
  return `#+TITLE: Spec Refinement Ledger

* Milestones

** M1: agentfs
   :PROPERTIES:
   :status: ${status}
   :subsystem: agentfs
   :latest_round: ${rounds.length}
   :END:

*** Deliverables
    - [ ] Reach convergence for subsystem \`agentfs\`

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
    expect(subsystem.bundleName).toBe('agentfs');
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
    expect(parseRefinementLedger(withBoth).subsystems.map(s => s.bundleName)).toEqual(['agentfs']);
  });
});

describe('the convergence gate', () => {
  it('requires two clean rounds from two distinct reviewers', () => {
    const twoClean = parseRefinementLedger(ledgerWith([round(1), round(2)]));
    expect(subsystemHasConverged(twoClean.subsystems[0])).toBe(true);
    expect(ledgerFullyConverged(twoClean)).toBe(true);
  });

  it('refuses a single clean round', () => {
    const oneClean = parseRefinementLedger(ledgerWith([round(1, { mustFix: 2 }), round(2)]));
    expect(subsystemHasConverged(oneClean.subsystems[0])).toBe(false);
  });

  it('refuses a single reviewer even after clean rounds', () => {
    const solo = parseRefinementLedger(
      ledgerWith([round(1, { reviewers: 'chatgpt' }), round(2, { reviewers: 'chatgpt' })]),
    );
    expect(subsystemHasConverged(solo.subsystems[0])).toBe(false);
  });

  it('refuses a round that introduced a contradiction', () => {
    const regressed = parseRefinementLedger(
      ledgerWith([round(1), round(2), round(3, { contradictions: 1 })]),
    );
    expect(subsystemHasConverged(regressed.subsystems[0])).toBe(false);
  });

  it('refuses while the frame-challenge lens is non-empty', () => {
    const framed = parseRefinementLedger(ledgerWith([round(1), round(2, { frame: 1 })]));
    expect(subsystemHasConverged(framed.subsystems[0])).toBe(false);
  });

  it('resets the survived-re-review streak when a round finds something', () => {
    const reset = parseRefinementLedger(ledgerWith([round(1), round(2), round(3, { mustFix: 1 })]));
    expect(convergenceSignals(reset.subsystems[0])).toEqual({
      cleanIndependentReviewers: 0,
      contradictionsIntroduced: 0,
      frameChallengeOpenCount: 0,
      survivedReReviews: 0,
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
        round(1, { reviewers: 'chatgpt:security' }),
        round(2, { reviewers: 'chatgpt:security' }),
        round(3),
      ]),
    );
    // The LATEST round has two clean reviewers, so it is eligible itself — but
    // the two rounds behind it each recorded only one, so the streak is 1.
    expect(convergenceSignals(oneReadable.subsystems[0])).toEqual({
      cleanIndependentReviewers: 2,
      contradictionsIntroduced: 0,
      frameChallengeOpenCount: 0,
      survivedReReviews: 1,
    });
    expect(subsystemHasConverged(oneReadable.subsystems[0])).toBe(false);

    // The same three rounds with both reviewers read throughout DO converge, so
    // the assertion above is about the reviewer count and not about the gate
    // simply never passing.
    const allReadable = parseRefinementLedger(ledgerWith([round(1), round(2), round(3)]));
    expect(convergenceSignals(allReadable.subsystems[0])?.survivedReReviews).toBe(3);
    expect(subsystemHasConverged(allReadable.subsystems[0])).toBe(true);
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
    const ledger = parseRefinementLedger(ledgerWith([round(1), round(2)]));
    const spec = renderLedgerStatus('/tmp/l.org', ledger, 'spec');
    expect(spec).toContain('NewMustFix');
    expect(spec).toContain('converged');
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'research')).toContain('FeaturesAdded');
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'plan')).toContain('CoherenceGaps');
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
    expect(rendered).toMatch(/agentfs\s+-\s+-\s+-\s+pending/);
  });

  it('narrows the table to the subsystems a selector names', () => {
    const ledger = parseRefinementLedger(
      `${ledgerWith([round(1)])}\n** M2: storage\n   :PROPERTIES:\n   :status: in_progress\n   :subsystem: storage\n   :END:\n`,
    );
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'spec')).toContain('storage');
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'spec', 'agentfs')).not.toContain('storage');
    expect(renderLedgerStatus('/tmp/l.org', ledger, 'spec', '*')).toContain('storage');
  });
});

describe('bundleMatchesGlob', () => {
  it('matches an exact name, a `*` wildcard, and nothing else', () => {
    expect(bundleMatchesGlob('agentfs', 'agentfs')).toBe(true);
    expect(bundleMatchesGlob('agentfs', 'agentfs-core')).toBe(false);
    expect(bundleMatchesGlob('*', 'anything')).toBe(true);
    expect(bundleMatchesGlob('agent*', 'agentfs')).toBe(true);
    expect(bundleMatchesGlob('*fs', 'agentfs')).toBe(true);
    expect(bundleMatchesGlob('agent*core', 'agentfs-core')).toBe(true);
    expect(bundleMatchesGlob('agent*core', 'storage')).toBe(false);
  });
});

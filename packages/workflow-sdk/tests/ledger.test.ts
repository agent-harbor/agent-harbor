/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import {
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
});

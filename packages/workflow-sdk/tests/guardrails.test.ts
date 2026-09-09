/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The guardrails are the checks that stand between a well-meaning model and a
 * destroyed specification, so each one is tested on the failure it exists to
 * stop — not merely on its happy path.
 */

import { describe, expect, it } from 'vitest';
import {
  addedLines,
  assertNotGutted,
  bundleTopic,
  contradictoryKeys,
  DESIGN_VOICE_BANNED_MARKERS,
  designVoiceViolations,
  guttingFloorViolation,
  lintDesignAsPlannedVoice,
  newlyIntroducedContradictions,
  parseSourceOfTruthAssignments,
  parseTriagedFindings,
  reviewIsOnTopic,
} from '../src/guardrails.js';

describe('design-as-planned voice', () => {
  it('flags history narration in an added line', () => {
    const original = '# Spec\n\n- The queue bounds retries.\n';
    const updated =
      '# Spec\n\n- The queue bounds retries.\n- This section was updated to add backoff.\n';
    const violations = designVoiceViolations(original, updated);
    expect(violations).toHaveLength(1);
    expect(violations[0]!.marker).toBe('was updated');
    expect(violations[0]!.line).toContain('backoff');
  });

  // Every marker on the list, stated INDEPENDENTLY of the list.
  //
  // Two mutations shaped this test, and the second is the interesting one:
  //
  //  1. The hand-picked cases above sample three of the list's TWENTY-TWO
  //     markers, so nineteen were unguarded. Deleting `'changed from'` from
  //     `DESIGN_VOICE_BANNED_MARKERS` left this whole suite green. The Rust twin
  //     (`crates/ah-cli/src/spec.rs`, byte-identical list, used by the
  //     `--apply-findings` voice-repair loop) sampled a DIFFERENT four and did
  //     catch that particular phrase — but it sampled only four, and deleting
  //     `"per the review"` there left its whole `spec::` suite green. And
  //     because the two lists are independent duplicates, neither language's
  //     suite can see an edit to the other's list at all.
  //  2. Re-writing this case to LOOP OVER `DESIGN_VOICE_BANNED_MARKERS` does not
  //     fix that: the deletion stays green, because a test that derives its
  //     cases from the constant it guards simply loses a case when the constant
  //     loses an entry. That is a gate whose input is stated by the thing being
  //     gated — the shape this campaign keeps finding.
  //
  // So the expected list is written out here, literally. It is also the parity
  // mechanism for the two implementations: the lists are byte-identical by
  // contract, so changing one language's markers means changing this golden list
  // and the Rust one, where a reviewer can see both halves of the change.
  it('bans exactly this list of markers, and trips on every one of them', () => {
    const expected = [
      'previously documented',
      'previously said',
      'previously specified',
      'previously stated',
      'previously required',
      'changed from',
      'addresses issue',
      'addresses the issue',
      'review found',
      'as noted in the review',
      'per the review',
      'changelog',
      'was updated',
      'has been updated',
      'now updated',
      'we updated',
      'updated to reflect',
      'updated to address',
      'was fixed',
      'has been fixed',
      'now fixed',
      'we fixed',
    ];
    expect(Array.from(DESIGN_VOICE_BANNED_MARKERS)).toEqual(expected);

    for (const marker of expected) {
      const original = '# S\n\n- Baseline.\n';
      // The scaffold carries no marker of its own, so the only thing this line
      // can trip is `marker` itself.
      const line = `- The retry budget ${marker} five attempts.`;
      const violations = designVoiceViolations(original, `${original}${line}\n`);
      expect(violations, `expected ${JSON.stringify(marker)} to trip the voice lint`).toEqual([
        { marker, line },
      ]);
    }
  });

  it('ignores a pre-existing slip that this edit did not add', () => {
    const original = '# Spec\n\n- The changelog lives elsewhere.\n';
    const updated = `${original}- Retries are bounded.\n`;
    expect(designVoiceViolations(original, updated)).toEqual([]);
  });

  it('leaves ordinary design prose alone', () => {
    const original = '# Spec\n';
    const updated =
      '# Spec\n- The external anchor updated to the joined head on every commit.\n' +
      '- A value previously seen for that lease is discarded.\n';
    expect(designVoiceViolations(original, updated)).toEqual([]);
  });

  it('counts repeats as a multiset, not a set', () => {
    expect(addedLines('a\na\n', 'a\na\na\n')).toEqual(['a']);
  });

  it('throws from the fatal wrapper and names the marker', () => {
    expect(() => lintDesignAsPlannedVoice('x\n', 'x\nWe fixed the retry budget.\n')).toThrow(
      /we fixed/,
    );
    expect(() => lintDesignAsPlannedVoice('x\n', 'x\ny\n')).not.toThrow();
  });

  it('catches an apply that narrated its own edit inside a long, otherwise-clean document', () => {
    // The failure the lint exists for: the round DID the work, but wrote the spec
    // as a record of the review rather than as the design. The repair pass needs
    // the offending LINES, not just a verdict, which is why the primitive returns
    // them.
    const original = Array.from({ length: 2500 }, (_, i) => `- Requirement ${i}.`).join('\n');
    const updated = [
      original,
      '- The retry budget was updated to five attempts to address the review finding.',
      '- Retries are bounded at five attempts with exponential backoff.',
      '- This section addresses issue R-14 raised by the security reviewer.',
    ].join('\n');

    const violations = designVoiceViolations(original, updated);
    expect(violations.map(v => v.marker).sort()).toEqual(['addresses issue', 'was updated']);
    // Only the offending lines are flagged: the legitimate design statement between
    // them survives, so a repair pass has something bounded to fix.
    expect(violations.every(v => !v.line.includes('bounded at five attempts'))).toBe(true);
    expect(() => lintDesignAsPlannedVoice(original, updated)).toThrow(/banned history marker/);
  });
});

describe('the gutting floor', () => {
  it('refuses a document collapsed to a summary', () => {
    const original = 'line\n'.repeat(200);
    expect(guttingFloorViolation(original, '# Summary\n')).toBeDefined();
    expect(() => assertNotGutted('Architecture.md', original, '# Summary\n')).toThrow(
      /Architecture\.md/,
    );
  });

  it('refuses the exact failure it exists for: a 2500-line spec returned as a two-line summary', () => {
    // The observed incident: a chat model asked to regenerate a long specification
    // answered with a précis of it. The floor is the last thing between that answer
    // and a committed, destroyed document.
    const spec = Array.from(
      { length: 2500 },
      (_, i) => `- Requirement ${i}: the subsystem holds invariant ${i} across restarts.`,
    ).join('\n');
    const summary =
      '# Architecture\n\nThis document describes the architecture of the subsystem.\n';

    expect(spec.split('\n')).toHaveLength(2500);
    const collapse = guttingFloorViolation(spec, summary);
    expect(collapse).toBeDefined();
    expect(collapse!.originalBytes).toBeGreaterThan(collapse!.updatedBytes * 4);
    expect(() => assertNotGutted('specs/demo/Architecture.md', spec, summary)).toThrow(
      /refusing to accept a gutted document/,
    );
  });

  it('still refuses a collapse that keeps a plausible-looking skeleton', () => {
    // Not just the degenerate case: an answer that keeps the headings and drops
    // every requirement under them is the same destruction, and reads as a real
    // document to anything that only checks "is it non-empty".
    const spec = Array.from(
      { length: 2500 },
      (_, i) => `- Requirement ${i}: the subsystem holds invariant ${i} across restarts.`,
    ).join('\n');
    const skeleton = ['# Architecture', '', '## Reliability', '', '## Security', ''].join('\n');
    expect(() => assertNotGutted('Architecture.md', spec, skeleton)).toThrow(
      /refusing to accept a gutted document/,
    );
  });

  it('is not tripped by a large real edit that rewrites a third of the document', () => {
    // A false positive discards an otherwise-complete round, so the floor has to
    // stay well clear of legitimate work.
    const spec = Array.from({ length: 2500 }, (_, i) => `- Requirement ${i}.`).join('\n');
    const edited = Array.from({ length: 1700 }, (_, i) => `- Requirement ${i}, restated.`).join(
      '\n',
    );
    expect(guttingFloorViolation(spec, edited)).toBeUndefined();
  });

  it('permits a real in-place edit that trims some prose', () => {
    const original = 'line\n'.repeat(200);
    const updated = 'line\n'.repeat(150);
    expect(guttingFloorViolation(original, updated)).toBeUndefined();
    expect(() => assertNotGutted('Architecture.md', original, updated)).not.toThrow();
  });

  it('does not fire on a document that started empty', () => {
    expect(guttingFloorViolation('   \n', '')).toBeUndefined();
  });
});

describe('single source of truth', () => {
  it('parses compact assignments and rejects prose', () => {
    const assignments = parseSourceOfTruthAssignments(
      '- **Seat charge**: `$12 per seat`\nRetry budget = 5\n' +
        'The system does the following: it retries, then it gives up.\n',
    );
    expect(assignments).toEqual([
      { key: 'seat charge', value: '$12 per seat' },
      { key: 'retry budget', value: '5' },
    ]);
  });

  it('detects one key assigned two values across documents', () => {
    const keys = contradictoryKeys(['Seat charge: $12 per seat\n', 'Seat charge: $18 per seat\n']);
    expect(Array.from(keys)).toEqual(['seat charge']);
  });

  it('treats cosmetic differences as the same value', () => {
    const keys = contradictoryKeys([
      'Seat charge: `$12 per seat`\n',
      '- **Seat charge**: $12 Per Seat\n',
    ]);
    expect(keys.size).toBe(0);
  });

  it('charges a round only for the contradictions it introduced', () => {
    const before = new Set(['seat charge']);
    const after = new Set(['seat charge', 'retry budget']);
    expect(newlyIntroducedContradictions(before, after)).toBe(1);
    // Resolving one never counts as introducing one.
    expect(newlyIntroducedContradictions(after, before)).toBe(0);
  });
});

describe('on-topic review detection', () => {
  const bundle =
    '# File: Enterprise-Control-Plane.md\n\n' +
    'The `auth_domain_policy` governs `verified_domain` and `include_subdomains`.\n';
  const topic = bundleTopic('control-plane', bundle);

  it('collects the bundle files and its distinctive vocabulary', () => {
    expect(Array.from(topic.files)).toEqual(['Enterprise-Control-Plane.md']);
    expect(topic.contentTokens.has('auth_domain_policy')).toBe(true);
    expect(topic.contentTokens.has('enterprise-control-plane')).toBe(true);
  });

  it('accepts a review naming no files at all', () => {
    expect(reviewIsOnTopic('There are no gaps here.', topic)).toBe(true);
  });

  it('accepts a thorough review that cites foreign specs in its dependencies section', () => {
    const review =
      'The `auth_domain_policy` needs a bound on `verified_domain` and `include_subdomains`.\n' +
      'External dependencies I could not verify: Billing.md, Identity.md.\n';
    expect(reviewIsOnTopic(review, topic)).toBe(true);
  });

  it('rejects a review that engages a different subsystem entirely', () => {
    const review = 'Billing.md does not define proration for annual plans.\n';
    expect(reviewIsOnTopic(review, topic)).toBe(false);
  });
});

describe('triage parsing', () => {
  it('keeps ACCEPT blocks and drops ALREADY_PRESENT ones', () => {
    const triage = [
      '- STATUS: ACCEPT',
      '  SEVERITY: HIGH',
      '  LOCATION: Architecture.md',
      '  SECTION: Reliability',
      '  SUMMARY: Define retry budgets.',
      '  INSTRUCTION: Specify bounded retries with exponential backoff.',
      '- STATUS: ALREADY_PRESENT',
      '  SEVERITY: low',
      '  LOCATION: Architecture.md',
      '  SECTION: Reliability',
      '  SUMMARY: No new findings.',
      '  INSTRUCTION: None.',
    ].join('\n');

    const findings = parseTriagedFindings(triage);
    expect(findings).toHaveLength(1);
    expect(findings[0]).toEqual({
      location: 'Architecture.md',
      section: 'Reliability',
      summary: 'Define retry budgets.',
      instruction: 'Specify bounded retries with exponential backoff.',
      severity: 'high',
    });
  });

  it('reports nothing for a wholly clean triage', () => {
    expect(parseTriagedFindings('- STATUS: ALREADY_PRESENT\n  LOCATION: a.md\n')).toEqual([]);
  });
});

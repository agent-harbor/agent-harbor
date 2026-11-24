/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * RS-AREQ5 and RS-AREQ6: the Tests and Implementation Details tabs read each
 * milestone's Verification entries, Implementation Details and Key Source
 * Files from the milestones files the branch changes.
 */

import { describe, expect, it, vi } from 'vitest';

import { emptyReviewRecord, type BranchChanges } from '../changes-api';
import { createMockChangesApi } from '../../../stand-ins/changes';
import {
  parseMilestoneReviews,
  readMilestoneReviews,
  sortVerifications,
  withMilestoneReviews,
} from '../milestone-review';
import { specSummary } from '../changes-vm';

const PLAN = `#+TITLE: OAuth2
* Milestones
** M1: Token exchange
:PROPERTIES:
:status: completed
:END:
*** Deliverables
- [x] Exchange
*** Verification
- name: pkce_challenge_is_s256
  status: passing
  file: tests/auth.test.ts
- name: state_mismatch_is_rejected
  status: failing
  description: A wrong state is refused.
- [ ] a pending check
*** Implementation Details
The client builds the URL with an S256 challenge.
Tokens stay on the server.
*** Key Source Files
- [[file:src/auth/oauth2.ts][oauth2.ts]]
- \`src/auth/token.ts\`
** M2: Rotation
*** Verification
- name: refresh_rotates
  status: pending
* Notes
Not a milestone.
`;

describe('parseMilestoneReviews', () => {
  it('reads each milestone with its entries, details and key files', () => {
    const [m1, m2] = parseMilestoneReviews('specs/OAuth2.milestones.org', PLAN);
    expect(m1).toMatchObject({ id: 'M1', title: 'Token exchange', status: 'completed' });
    expect(m1!.verifications).toEqual([
      { name: 'pkce_challenge_is_s256', status: 'passing', file: 'tests/auth.test.ts' },
      {
        name: 'state_mismatch_is_rejected',
        status: 'failing',
        description: 'A wrong state is refused.',
      },
      { name: 'a pending check', status: 'pending' },
    ]);
    expect(m1!.implementationDetails).toBe(
      'The client builds the URL with an S256 challenge.\nTokens stay on the server.',
    );
    expect(m1!.keySourceFiles).toEqual(['src/auth/oauth2.ts', 'src/auth/token.ts']);
    expect(m2).toMatchObject({ id: 'M2', status: 'planned', implementationDetails: '' });
    expect(m2!.verifications.map(v => v.status)).toEqual(['pending']);
  });

  it('sorts failing first, then pending, then passing (RS-AREQ5)', () => {
    const [m1] = parseMilestoneReviews('p.milestones.org', PLAN);
    expect(sortVerifications(m1!.verifications).map(v => v.status)).toEqual([
      'failing',
      'pending',
      'passing',
    ]);
  });
});

describe('readMilestoneReviews', () => {
  const branch = (paths: string[]): BranchChanges => ({
    repo: 'r',
    branch: 'feature/oauth2',
    sessionId: 's1',
    stage: 'working',
    record: {
      ...emptyReviewRecord(),
      spec_files: paths.map(path => ({
        path,
        status: 'modified',
        category: 'spec',
        wide_blast_radius: false,
      })),
      test_files: [
        { path: 'tests/auth.test.ts', status: 'added', category: 'test', wide_blast_radius: false },
      ],
    },
    byMilestone: [],
    byCommit: [],
  });

  it("reads the branch's changed milestones files from its session and marks added tests", async () => {
    const read = vi.fn(async () => PLAN);
    const reviews = await readMilestoneReviews(
      [branch(['specs/OAuth2.md', 'specs/OAuth2.milestones.org'])],
      { read },
    );
    expect(read).toHaveBeenCalledTimes(1);
    expect(read).toHaveBeenCalledWith('s1', 'specs/OAuth2.milestones.org');
    expect(reviews.map(r => r.id)).toEqual(['M1', 'M2']);
    expect(reviews[0]!.branch).toBe('feature/oauth2');
    expect(reviews[0]!.verifications[0]).toMatchObject({ file: 'tests/auth.test.ts', added: true });
  });

  it("also reads the session's listed plans, and leaves out a file it cannot read", async () => {
    const reviews = await readMilestoneReviews([branch([])], {
      milestoneFiles: async () => ['a.milestones.org', 'b.milestones.org'],
      read: async (_s, path) => {
        if (path === 'b.milestones.org') throw new Error('404');
        return PLAN;
      },
    });
    expect(reviews.map(r => r.file)).toEqual(['a.milestones.org', 'a.milestones.org']);
  });

  it('adds the reader to a client (production wiring)', async () => {
    const api = withMilestoneReviews(createMockChangesApi(), { read: async () => PLAN });
    const reviews = await api.milestoneReviews!([branch(['x.milestones.org'])]);
    expect(reviews).toHaveLength(2);
  });
});

describe('specSummary', () => {
  it("keeps the source's summary, else says what the AREQ changes and the diff do", () => {
    const file = {
      path: 'specs/A.md',
      status: 'modified' as const,
      category: 'spec' as const,
      wide_blast_radius: false,
      patch: '@@ -1 +1,2 @@\n-a\n+b\n+c\n',
    };
    expect(specSummary({ ...file, summary: 'Written' }, [])).toBe('Written');
    expect(
      specSummary(file, [
        { id: 'A-AREQ2', change: 'added' },
        { id: 'A-AREQ3', change: 'added' },
        { id: 'A-AREQ1', change: 'modified' },
      ]),
    ).toBe('Adds A-AREQ2, A-AREQ3; Changes A-AREQ1 · +2 −1');
    expect(specSummary(file, [])).toBe('Prose changes, no AREQ changed · +2 −1');
  });
});

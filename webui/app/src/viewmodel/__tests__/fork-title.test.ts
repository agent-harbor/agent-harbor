/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { forkDisplayTitle, forkName } from '../fork-title';

const snapshot = { id: 'snap-1' } as never;
const branches = [
  { id: 'ahfs-original', name: 'main work' },
  { id: 'ahfs-fork', name: 'try the keychain fix' },
  { id: 'ahfs-unnamed' },
];

describe('a fork names itself in its title (operator, 2026-11-21)', () => {
  it('finds the name of the branch backing a fork', () => {
    expect(
      forkName(
        {
          forkedFrom: { parentSessionId: 'p', snapshot },
          agentharborfsBranchId: 'ahfs-fork',
        },
        branches,
      ),
    ).toBe('try the keychain fix');
    // The fork point's branch when the record names no backing branch.
    expect(
      forkName({ forkedFrom: { parentSessionId: 'p', snapshot, branchId: 'ahfs-fork' } }, branches),
    ).toBe('try the keychain fix');
  });

  it('gives the original session, an unnamed fork and an unlisted branch no name', () => {
    expect(forkName({ agentharborfsBranchId: 'ahfs-original' }, branches)).toBeUndefined();
    expect(
      forkName(
        { forkedFrom: { parentSessionId: 'p', snapshot }, agentharborfsBranchId: 'ahfs-unnamed' },
        branches,
      ),
    ).toBeUndefined();
    expect(
      forkName(
        { forkedFrom: { parentSessionId: 'p', snapshot }, agentharborfsBranchId: 'gone' },
        branches,
      ),
    ).toBeUndefined();
    expect(forkName(null, branches)).toBeUndefined();
  });

  it('appends the name once, and leaves a title without one alone', () => {
    expect(forkDisplayTitle('Fix the CI signing', 'try the keychain fix')).toBe(
      'Fix the CI signing · try the keychain fix',
    );
    expect(
      forkDisplayTitle('Fix the CI signing (try the keychain fix)', 'try the keychain fix'),
    ).toBe('Fix the CI signing (try the keychain fix)');
    expect(forkDisplayTitle('Fix the CI signing', undefined)).toBe('Fix the CI signing');
  });
});

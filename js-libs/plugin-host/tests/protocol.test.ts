// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, it, expect } from 'vitest';
import { negotiate, validateMessage } from '../src/protocol.js';
import { allGoldenNames, loadGolden } from './helpers.js';

describe('Plugin Protocol conformance (T0)', () => {
  it('test_protocol_golden_conforms_to_schema', () => {
    const names = allGoldenNames();
    expect(names.length).toBeGreaterThan(0);

    for (const name of names) {
      const packet = loadGolden(name);
      const { valid, errors } = validateMessage(packet);
      expect(valid, `golden ${name} failed schema: ${errors.join('; ')}`).toBe(true);
    }

    // Negative control: a rubber-stamp validator would pass this too.
    const bad = { method: 'panel/web/frame', params: { contributionId: 'x' } };
    expect(validateMessage(bad).valid).toBe(false);
  });
});

describe('Version negotiation', () => {
  it('negotiates a newer minor DOWN to the host minor', () => {
    expect(negotiate('1.9')).toEqual({ agreed: true, major: 1, minor: 8, version: '1.8' });
    expect(negotiate('1.8')).toEqual({ agreed: true, major: 1, minor: 8, version: '1.8' });
    expect(negotiate('1.7')).toEqual({ agreed: true, major: 1, minor: 7, version: '1.7' });
    expect(negotiate('1.6')).toEqual({ agreed: true, major: 1, minor: 6, version: '1.6' });
    expect(negotiate('1.5')).toEqual({ agreed: true, major: 1, minor: 5, version: '1.5' });
    expect(negotiate('1.4')).toEqual({ agreed: true, major: 1, minor: 4, version: '1.4' });
    expect(negotiate('1.3')).toEqual({ agreed: true, major: 1, minor: 3, version: '1.3' });
    expect(negotiate('1')).toEqual({ agreed: true, major: 1, minor: 0, version: '1.0' });
  });

  it('rejects an incompatible major', () => {
    expect(negotiate('2.0')).toEqual({ agreed: false, peerMajor: 2, hostMajor: 1 });
  });
});

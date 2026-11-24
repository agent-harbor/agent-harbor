/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The data-source audit page's rows and chain line (SDS6): ids, counts and
 * grants, never content, as `ah audit data-sources` prints them.
 */

import { describe, expect, it } from 'vitest';

import { STAND_IN_AUDIT_RECORDS } from '../../../stand-ins/data-source-audit';
import { auditRow, chainLine } from '../data-source-audit-page-vm';

describe('the data-source audit rows', () => {
  it('shows a read as its counts, its masking and who read what', () => {
    const [, unmasked, stepUp, , agentRead] = STAND_IN_AUDIT_RECORDS.map(auditRow);
    expect(unmasked).toMatchObject({
      decision: 'allow (step-up-grant)',
      who: 'human-ui:0a1b2c3d4e5f6071',
      what: 'chat-history/sessions/s-1',
      details: '1 items, 512 bytes, unmasked',
    });
    expect(agentRead?.details).toBe('14 items, 48211 bytes, 3 masked');
    expect(agentRead?.who).toBe('agent:sess-oauth2');
    expect(stepUp).toMatchObject({ what: '-', details: 'history-passphrase' });
  });

  it('states whether the chain verifies, and where it breaks', () => {
    expect(chainLine({ records: [], chain: { verified: true } })).toBe('Audit chain: verified.');
    expect(chainLine({ records: [], chain: { verified: false, brokenAt: 'seq 3' } })).toBe(
      'Audit chain: BROKEN (seq 3).',
    );
    expect(chainLine({ records: [] })).toBe('Audit chain: BROKEN (unknown link).');
  });
});

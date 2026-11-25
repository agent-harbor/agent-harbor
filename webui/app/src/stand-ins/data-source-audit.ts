/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the data-source audit page (WTA-AREQ10): a short
 * hash-chained log (an agent's masked history read, a refused step-up, the
 * granted one and the unmasked read it allowed, a step-up method change),
 * shaped like `GET /api/v1/audit/data-sources`.
 */

import type { DataSourceAuditListing, DataSourceAuditRecord } from '../lib/data-access';
import type { DataSourceAuditPageServices } from '../pages/data-source-audit/services';

const HUMAN = { kind: 'human-ui', credential: '0a1b2c3d4e5f6071' };

/** Newest first, as the daemon lists them. */
export const STAND_IN_AUDIT_RECORDS: DataSourceAuditRecord[] = [
  {
    seq: 5,
    decidedAt: '2026-11-24T10:04:12+00:00',
    verb: 'step-up.methods',
    decision: 'allow',
    reason: 'granted',
    detail: { principal: HUMAN, method: 'passkey' },
  },
  {
    seq: 4,
    decidedAt: '2026-11-24T10:00:02+00:00',
    verb: 'data-source.read',
    decision: 'allow',
    reason: 'step-up-grant',
    resource: 'chat-history/sessions/s-1',
    detail: { principal: HUMAN, itemCount: 1, bytes: 512, masked: 0, maskingLifted: true },
  },
  {
    seq: 3,
    decidedAt: '2026-11-24T10:00:01+00:00',
    verb: 'data-source.step-up',
    decision: 'allow',
    reason: 'granted',
    detail: { principal: HUMAN, method: 'history-passphrase' },
  },
  {
    seq: 2,
    decidedAt: '2026-11-24T09:59:40+00:00',
    verb: 'data-source.step-up',
    decision: 'deny',
    reason: 'verification-failed',
    detail: { principal: HUMAN, method: 'history-passphrase' },
  },
  {
    seq: 1,
    decidedAt: '2026-11-24T09:12:08+00:00',
    verb: 'data-source.read',
    decision: 'allow',
    reason: 'granted',
    resource: 'chat-history/sessions',
    detail: {
      principal: { kind: 'agent', sessionId: 'sess-oauth2' },
      itemCount: 14,
      bytes: 48_211,
      masked: 3,
    },
  },
];

export interface StandInAuditOptions {
  /** The log cannot be read (no session cookie): the read answers `null`. */
  unavailable?: boolean;
  /** The chain does not verify at this link. */
  brokenAt?: string;
  records?: DataSourceAuditRecord[];
}

export function createStandInDataSourceAuditServices(
  options: StandInAuditOptions = {},
): DataSourceAuditPageServices {
  return {
    readAudit: async (): Promise<DataSourceAuditListing | null> =>
      options.unavailable
        ? null
        : {
            records: options.records ?? STAND_IN_AUDIT_RECORDS,
            chain: options.brokenAt
              ? { verified: false, brokenAt: options.brokenAt }
              : { verified: true },
          },
  };
}

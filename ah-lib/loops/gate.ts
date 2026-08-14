/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Reading a refinement ledger's gate from disk.
 *
 * The gate itself is pure and lives in `@agent-harbor/workflow-sdk`; this is
 * the thin filesystem edge the phase gates consult.
 */

import * as fs from 'fs';
import { ledgerFullyConverged, parseRefinementLedger } from '@agent-harbor/workflow-sdk';

/**
 * Whether every subsystem in the ledger at `ledgerPath` has passed the gate.
 *
 * A ledger that cannot be read is NOT converged. The gate exists to stop a
 * phase starting on unfinished inputs, so an unreadable ledger must fail
 * closed — treating it as passed would let the exact situation the gate
 * guards against through unnoticed.
 */
export function ledgerConverged(ledgerPath: string): boolean {
  try {
    return ledgerFullyConverged(parseRefinementLedger(fs.readFileSync(ledgerPath, 'utf8')));
  } catch {
    return false;
  }
}

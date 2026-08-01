/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import * as fs from 'fs';
import { parseArgs, getLedgerPath, runLoop } from '../utils.js';

function executeStatus() {
  const { projectName } = parseArgs();

  const ledgerPath = getLedgerPath(projectName);

  if (!fs.existsSync(ledgerPath)) {
    throw new Error(`Ledger not found at ${ledgerPath}`);
  }

  console.log(`=== Spec Refinement Ledger Dashboard ===`);
  console.log(`Project: ${projectName}`);
  console.log(`Ledger: ${ledgerPath}\n`);

  const ledgerContent = fs.readFileSync(ledgerPath, 'utf8');
  console.log(ledgerContent);
}

runLoop('spec-status', executeStatus);

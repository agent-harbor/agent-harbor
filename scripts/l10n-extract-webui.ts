// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The TypeScript leg of `just l10n-extract [--check]`: templates, PO merge and
 * the msg typings (webui/shared/src/l10n/tooling/extract.ts). With --check it
 * writes nothing and fails when a file is stale.
 */

import { extractWebui } from '../webui/shared/src/l10n/tooling/extract';

const check = process.argv.slice(2).includes('--check');
const changed = extractWebui({ check });
for (const path of changed) process.stdout.write(`${check ? 'stale' : 'wrote'}: ${path}\n`);
if (check && changed.length > 0) {
  process.stdout.write('run `just l10n-extract` and commit the result\n');
  process.exitCode = 1;
}

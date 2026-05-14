/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import path from 'node:path';

export async function writeEvidence(name: string, data: unknown): Promise<string> {
  const dir =
    process.env['AH_VSCODE_E2E_ARTIFACT_DIR'] ?? path.join(process.cwd(), 'test-results', 'wdio');
  await fs.mkdir(dir, { recursive: true });
  const safeName = name.replace(/[^a-zA-Z0-9._-]/g, '-');
  const filePath = path.join(dir, `${safeName}-${process.pid}-${Date.now()}.json`);
  await fs.writeFile(filePath, `${JSON.stringify(data, null, 2)}\n`);
  return filePath;
}

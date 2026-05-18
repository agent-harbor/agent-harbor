/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs';
import path from 'node:path';
import { randomUUID } from 'node:crypto';

function evidenceDirectory(): string | undefined {
  const configured = process.env['AH_VSCODE_E2E_ARTIFACT_DIR'];
  return configured && configured.length > 0 ? configured : undefined;
}

function safeName(value: string): string {
  return value.replace(/[^a-zA-Z0-9._-]/g, '-');
}

export function isE2eEvidenceEnabled(): boolean {
  return evidenceDirectory() !== undefined;
}

export function writeE2eEvidenceSync(name: string, data: Record<string, unknown>): void {
  const dir = evidenceDirectory();
  if (dir === undefined) {
    return;
  }

  try {
    fs.mkdirSync(dir, { recursive: true });
    const filePath = path.join(
      dir,
      `extension-${safeName(name)}-${process.pid}-${Date.now()}-${randomUUID()}.json`,
    );
    fs.writeFileSync(
      filePath,
      `${JSON.stringify({ timestamp: new Date().toISOString(), pid: process.pid, ...data }, null, 2)}\n`,
    );
  } catch {
    // Evidence is test-only and must not affect normal extension behavior.
  }
}

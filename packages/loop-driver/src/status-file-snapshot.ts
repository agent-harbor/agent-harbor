/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Snapshot helpers for milestone/status-file inputs.
 */

import * as fs from 'node:fs/promises';
import {
  parseStatusFileFromPath,
  writeStatusFile,
  type StatusFile,
} from '@agent-harbor/milestones-file';

export interface StatusFileSnapshotRecorder {
  recordStatusFileSnapshot(content: string, label: string): Promise<string>;
}

export async function readStatusFileSnapshotContent(
  statusFilePath: string,
  parsedStatusFile?: StatusFile,
): Promise<string> {
  const stat = await fs.stat(statusFilePath);
  if (!stat.isDirectory()) {
    return fs.readFile(statusFilePath, 'utf-8');
  }

  const statusFile = parsedStatusFile ?? (await parseStatusFileFromPath(statusFilePath));
  return writeStatusFile(statusFile);
}

export async function recordStatusFileSnapshotFromPath(
  recorder: StatusFileSnapshotRecorder,
  statusFilePath: string,
  label: string,
  parsedStatusFile?: StatusFile,
): Promise<string> {
  const content = await readStatusFileSnapshotContent(statusFilePath, parsedStatusFile);
  return recorder.recordStatusFileSnapshot(content, label);
}
